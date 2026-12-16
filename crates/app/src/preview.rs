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
//! On Windows, an image on this computer Rune can't show (HEIC without system libheif, camera
//! RAW, over 8192 pixels a side) shows the large thumbnail Windows makes of it instead, when
//! Windows can make one.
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
use std::time::Duration;

use openexplorer_i18n::{t, tr};
use rune::{Align, ByteStream, Cursor, El, Image, ImageCache, ImageLimits, Key, KeyEvent, MediaStream, Mods, Player, PlayerState, SurfaceFit, Tx, Waker, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, ImageZoom, Kit, Preview, Slider, Spinner, image_zoom};

use crate::layout::PICKER_PANE;
use crate::model::{Entry, Kind, Location, format_date, format_size, shown};
use crate::preview_pdf::{self, Zoom};
use crate::preview_text::{self, Doc, Form};
use crate::{Msg, State, icons, ui};

/// The most bytes read of an image in a cloud or on a server (or a file here this big), or of a
/// PDF anywhere: past it, the preview says it's too large instead. A text file's is
/// [`preview_text::CAP`].
pub const CAP: u64 = 64 << 20;

/// Block size fetched on demand and cached for remote media streaming (`512 KiB`).
const STREAM_BLOCK: u64 = 512 << 10;
/// Maximum cached blocks per open remote media stream (`24 × 512 KiB = 12 MiB`).
const STREAM_CACHE_BLOCKS: usize = 24;
/// Save-dialog checkbox identifier for opening the saved WebP file afterward.
pub const CB_OPEN_AFTER_SAVE: &str = "open_after_save";

/// Width of Rune's zoom bar under the image (`image_zoom::Preview`), which it centres on its own:
/// 2 pt of padding each side, three 24 pt icon buttons (−, +, close), the level's 68 pt, a 1 pt
/// divider with 2 pt each side and four 2 pt gaps between its five parts:
/// 4 + 72 + 68 + 5 + 8 = 157. The counter sits left of it.
const ZOOM_BAR_W: f32 = 157.0;
/// Width of the video and audio control bar under the preview, which sits centred like Rune's
/// zoom bar: play/pause, elapsed time, seek slider, duration, divider, mute, volume slider,
/// divider and close. The counter sits left of it.
const MEDIA_BAR_W: f32 = 460.0;
/// From the window's top to the header, and from the bottom to the counter (Rune's zoom bar sits
/// as far up from the bottom).
pub(crate) const EDGE: f32 = 12.0;
/// The arrows' chips, square.
const CHIP: f32 = 30.0;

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
}

impl Previews {
    pub fn start(&mut self, images: ImageCache) {
        self.images = Some(images);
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
        e.ext().as_deref().is_some_and(crate::win_preview::WinPreviewHost::supports_extension)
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

/// Whether `e` is a video or an audio file.
fn is_media(e: &Entry) -> bool {
    matches!(e.kind(), Kind::Video | Kind::Audio)
}

/// The video and audio formats this system's player is tried on: others show why there's no
/// preview, and nothing is downloaded for them. On macOS, only the formats AVFoundation is known
/// to read (Rune refuses Ogg, WebM and Matroska there; AVI, Windows Media and MPEG files aren't
/// AVFoundation's either); on Windows, Media Foundation opens all but Flash video; on Linux,
/// GStreamer opens what its plugins installed do, and says so when it can't.
fn plays(e: &Entry) -> bool {
    if !is_media(e) {
        return false;
    }
    let ext = e.ext();
    let ext = ext.as_deref();
    if cfg!(target_os = "macos") {
        matches!(ext, Some("mp4" | "m4v" | "mov" | "mp3" | "m4a" | "aac" | "wav" | "flac"))
    } else if cfg!(windows) {
        ext != Some("flv")
    } else {
        true
    }
}

/// The MIME type of a video or audio file named with `ext`, which the player is handed with
/// the bytes read into memory.
fn media_mime(ext: &str) -> &'static str {
    match ext {
        "mp4" => "video/mp4",
        "m4v" => "video/x-m4v",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "wmv" => "video/x-ms-wmv",
        "flv" => "video/x-flv",
        "mpg" | "mpeg" => "video/mpeg",
        "m2ts" => "video/mp2t",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "aac" => "audio/aac",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "opus" => "audio/opus",
        "wma" => "audio/x-ms-wma",
        _ => "application/octet-stream",
    }
}

/// The formats this build decodes: standard web/desktop images, AVIF, JPEG XL, OpenEXR, and
/// HEIF/HEIC (via system `libheif` loaded at runtime; when it isn't installed, `tick` falls back
/// to Windows' thumbnail on a local file or says the format has no preview). Other images (RAW)
/// show why there's no preview, and nothing is downloaded for them; on Windows, one here shows
/// Windows' thumbnail. RAW files stay away from the decoder even when shaped like a TIFF (NEF, ARW,
/// DNG): it would show the small picture inside, or the sensor's data, as if it were the photo.
fn decodes(e: &Entry) -> bool {
    matches!(e.ext().as_deref(), Some("jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "heic" | "heif" | "ico" | "svg" | "svgz" | "tif" | "tiff" | "avif" | "jxl" | "exr"))
}

const TIFF_MAX_ALLOC: u64 = 256 << 20;

fn map_tiff_error(err: image::ImageError) -> rune::ImageError {
    match err {
        image::ImageError::Limits(_) => rune::ImageError("TIFF image exceeds pixel budget".into()),
        other => rune::ImageError(other.to_string()),
    }
}

fn entry_modified_secs(e: &Entry) -> Option<u64> {
    e.modified.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs())
}

pub(crate) fn is_tiff_path(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff"))
}

pub(crate) fn is_tiff_bytes(bytes: &[u8]) -> bool {
    bytes.starts_with(b"II\x2A\0") || bytes.starts_with(b"MM\0\x2A") || bytes.starts_with(b"II\x2B\0") || bytes.starts_with(b"MM\0\x2B")
}

fn valid_jpeg_chunk_dims((jw, jh): (u32, u32), chunk_w: u32, chunk_h: u32) -> bool {
    jw > 0
        && jh > 0
        && jw <= chunk_w
        && jh <= chunk_h
        && u64::from(jw).saturating_mul(u64::from(jh)).saturating_mul(4) <= TIFF_MAX_ALLOC
}

fn validate_jpeg_chunk(data: &[u8], chunk_w: u32, chunk_h: u32) -> Result<(), rune::ImageError> {
    use zune_jpeg::zune_core::{bytestream::ZCursor, options::DecoderOptions};
    let mut opts = DecoderOptions::default()
        .set_max_width(chunk_w as usize)
        .set_max_height(chunk_h as usize);
    let mut jdec = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), opts);
    jdec.decode_headers().map_err(|err| match err {
        zune_jpeg::errors::DecodeErrors::Format(ref s) if s.contains("greater than") => {
            rune::ImageError("TIFF image exceeds pixel budget".into())
        }
        other => rune::ImageError(other.to_string()),
    })?;
    if let Some(cs) = jdec.input_colorspace() {
        opts = opts.jpeg_set_out_colorspace(cs);
        jdec.set_options(opts);
    }
    let Some(info) = jdec.info() else {
        return Err(rune::ImageError("TIFF image exceeds pixel budget".into()));
    };
    let dims = (u32::from(info.width), u32::from(info.height));
    let out_ok = jdec.output_buffer_size().is_some_and(|n| (n as u64) <= TIFF_MAX_ALLOC);
    if !valid_jpeg_chunk_dims(dims, chunk_w, chunk_h) || !out_ok {
        return Err(rune::ImageError("TIFF image exceeds pixel budget".into()));
    }
    Ok(())
}

/// Validates TIFF chunk/tile dimensions and embedded `ModernJPEG` chunk headers before
/// `image::codecs::tiff` decodes (`tiff-0.11.3` sizes scratch allocations from `TileWidth` and
/// runs `zune_jpeg` on `ModernJPEG` strips/tiles with default 16K×16K options).
fn preflight_tiff(bytes: &[u8], max_source_side: u32, max_source_pixels: u64) -> Result<(), rune::ImageError> {
    use tiff::tags::Tag;
    let map_tiff = |err: tiff::TiffError| -> rune::ImageError {
        match err {
            tiff::TiffError::LimitsExceeded => rune::ImageError("TIFF image exceeds pixel budget".into()),
            other => rune::ImageError(other.to_string()),
        }
    };
    let mut lim = tiff::decoder::Limits::unlimited();
    lim.decoding_buffer_size = TIFF_MAX_ALLOC as usize;
    lim.intermediate_buffer_size = 64 << 20;
    lim.ifd_value_size = 4 << 20;
    let mut dec = tiff::decoder::Decoder::new(std::io::Cursor::new(bytes))
        .map_err(map_tiff)?
        .with_limits(lim);
    let (w, h) = dec.dimensions().map_err(map_tiff)?;
    let is_tiled = dec.find_tag(Tag::TileWidth).map_err(map_tiff)?.is_some();
    let (chunk_w, raw_chunk_h) = dec.chunk_dimensions();
    // Baseline single-strip TIFFs routinely encode RowsPerStrip = u32::MAX; clamp strip height to `h`,
    // whereas tiled TIFFs allocate `chunk_row_bytes` from raw TileWidth/TileLength.
    let chunk_h = if is_tiled { raw_chunk_h } else { raw_chunk_h.min(h) };
    let samples = dec.find_tag_unsigned::<u32>(Tag::SamplesPerPixel).map_err(map_tiff)?.unwrap_or(1);
    let bits = dec.find_tag_unsigned_vec::<u32>(Tag::BitsPerSample).map_err(map_tiff)?.unwrap_or_else(|| vec![1]);
    let min_bits = bits.iter().copied().min().unwrap_or(0);
    let max_bits = bits.iter().copied().max().unwrap_or(0);
    let bytes_per_sample = u64::from(max_bits.div_ceil(8));
    let row_bytes = u64::from(chunk_w)
        .checked_mul(u64::from(samples))
        .and_then(|s| s.checked_mul(bytes_per_sample));
    let chunk_bytes = row_bytes.and_then(|r| r.checked_mul(u64::from(chunk_h)));
    let rgba_bytes = u64::from(w).checked_mul(u64::from(h)).and_then(|px| px.checked_mul(4));
    if w == 0
        || h == 0
        || chunk_w == 0
        || chunk_h == 0
        || w > max_source_side
        || h > max_source_side
        || u64::from(w).saturating_mul(u64::from(h)) > max_source_pixels
        || rgba_bytes.is_none_or(|b| b > TIFF_MAX_ALLOC)
        || chunk_w > max_source_side
        || chunk_h > max_source_side
        || chunk_w > w.saturating_add(4096)
        || chunk_h > h.saturating_add(4096)
        || samples == 0
        || samples > 8
        || min_bits == 0
        || max_bits > 64
        || row_bytes.is_none_or(|b| b > (64 << 20))
        || chunk_bytes.is_none_or(|b| b > TIFF_MAX_ALLOC)
    {
        return Err(rune::ImageError("TIFF image exceeds pixel budget".into()));
    }
    if matches!(dec.find_tag_unsigned::<u32>(Tag::Compression).map_err(map_tiff)?, Some(7)) {
        let (off_tag, cnt_tag) = if is_tiled {
            (Tag::TileOffsets, Tag::TileByteCounts)
        } else {
            (Tag::StripOffsets, Tag::StripByteCounts)
        };
        let offsets = dec.get_tag_u64_vec(off_tag).map_err(map_tiff)?;
        let counts = dec.get_tag_u64_vec(cnt_tag).map_err(map_tiff)?;
        if offsets.len() != counts.len() || offsets.is_empty() || offsets.len() > 65_536 {
            return Err(rune::ImageError("TIFF image exceeds pixel budget".into()));
        }
        let jpeg_tables = match dec.find_tag(Tag::JPEGTables).map_err(map_tiff)? {
            Some(val) => {
                let t = val.into_u8_vec().map_err(map_tiff)?;
                if t.len() < 2 || t.len() > (4 << 20) {
                    return Err(rune::ImageError("TIFF image exceeds pixel budget".into()));
                }
                Some(t)
            }
            None => None,
        };
        let mut combined = Vec::new();
        for (off, len) in offsets.into_iter().zip(counts) {
            let Some(end) = off.checked_add(len) else {
                return Err(rune::ImageError("TIFF image exceeds pixel budget".into()));
            };
            let (Ok(start), Ok(end)) = (usize::try_from(off), usize::try_from(end)) else {
                return Err(rune::ImageError("TIFF image exceeds pixel budget".into()));
            };
            let Some(slice) = bytes.get(start..end) else {
                return Err(rune::ImageError("TIFF image exceeds pixel budget".into()));
            };
            if let Some(tables) = jpeg_tables.as_deref() {
                if slice.len() < 2 {
                    return Err(rune::ImageError("TIFF image exceeds pixel budget".into()));
                }
                let prefix = &tables[..tables.len() - 2];
                let rest = &slice[2..];
                if prefix.len().saturating_add(rest.len()) > (64 << 20) {
                    return Err(rune::ImageError("TIFF image exceeds pixel budget".into()));
                }
                combined.clear();
                combined.extend_from_slice(prefix);
                combined.extend_from_slice(rest);
                validate_jpeg_chunk(&combined, chunk_w, chunk_h)?;
            } else {
                if slice.len() > (64 << 20) {
                    return Err(rune::ImageError("TIFF image exceeds pixel budget".into()));
                }
                validate_jpeg_chunk(slice, chunk_w, chunk_h)?;
            }
        }
    }
    Ok(())
}

fn decode_tiff_to_png(
    bytes: &[u8],
    max_source_side: u32,
    max_source_pixels: u64,
    target_max_side: Option<u32>,
) -> Result<Arc<[u8]>, rune::ImageError> {
    preflight_tiff(bytes, max_source_side, max_source_pixels)?;
    use image::ImageDecoder as _;
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Tiff);
    let mut img_limits = image::Limits::no_limits();
    img_limits.max_image_width = Some(max_source_side);
    img_limits.max_image_height = Some(max_source_side);
    img_limits.max_alloc = Some(TIFF_MAX_ALLOC);
    reader.limits(img_limits);
    let mut decoder = reader.into_decoder().map_err(map_tiff_error)?;
    let (w, h) = decoder.dimensions();
    let rgba_bytes = u64::from(w).checked_mul(u64::from(h)).and_then(|px| px.checked_mul(4));
    // Reject absurd allocations before DynamicImage::from_decoder calls vec![0; decoder.total_bytes()],
    // and keep expanded RGBA8 within 256 MiB too.
    if w == 0
        || h == 0
        || u64::from(w).saturating_mul(u64::from(h)) > max_source_pixels
        || decoder.total_bytes() > TIFF_MAX_ALLOC
        || rgba_bytes.is_none_or(|b| b > TIFF_MAX_ALLOC)
    {
        return Err(rune::ImageError("TIFF image exceeds pixel budget".into()));
    }
    let orient = decoder.orientation().ok();
    let mut img = image::DynamicImage::from_decoder(decoder).map_err(map_tiff_error)?;
    if let Some(o) = orient {
        img.apply_orientation(o);
    }
    let rgba = img.into_rgba8();
    let (mut w, mut h) = rgba.dimensions();
    let mut raw = rgba.into_raw();
    if let Some(target) = target_max_side
        && target > 0
        && w.max(h) > target
    {
        let scale = f64::from(target) / f64::from(w.max(h));
        let nw = ((f64::from(w) * scale).round() as u32).clamp(1, target);
        let nh = ((f64::from(h) * scale).round() as u32).clamp(1, target);
        raw = rune::downsample_rgba(w, h, &raw, nw, nh)?;
        w = nw;
        h = nh;
    }
    let png = rune::encode_png_rgba8(w, h, &raw)?;
    Ok(Arc::from(png))
}

/// Decodes in-memory TIFF bytes via `image` on Rune's fetch pool because `rune-image` dropped
/// built-in TIFF support.
pub(crate) fn load_tiff_bytes(
    images: &ImageCache,
    bytes: Arc<[u8]>,
    max_source_side: u32,
    max_source_pixels: u64,
    target_max_side: Option<u32>,
    limits: ImageLimits,
) -> Image {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"oe-tiff-bytes\0");
    hasher.update(target_max_side.unwrap_or(0).to_le_bytes());
    hasher.update(&bytes);
    let key: [u8; 32] = hasher.finalize().into();
    images.fetch_keyed_with_limits(key, limits, move |_| decode_tiff_to_png(&bytes, max_source_side, max_source_pixels, target_max_side))
}

/// Decodes a local TIFF file via `image` on Rune's fetch pool using caller-provided size and mtime
/// for cache invalidation (never calling `std::fs::metadata` on the UI thread).
#[allow(clippy::too_many_arguments)]
pub(crate) fn load_tiff_file(
    images: &ImageCache,
    path: PathBuf,
    len: u64,
    modified_secs: Option<u64>,
    max_source_side: u32,
    max_source_pixels: u64,
    target_max_side: Option<u32>,
    limits: ImageLimits,
) -> Image {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"oe-tiff-file\0");
    hasher.update(path.as_os_str().as_encoded_bytes());
    hasher.update(target_max_side.unwrap_or(0).to_le_bytes());
    hasher.update(len.to_le_bytes());
    if let Some(secs) = modified_secs {
        hasher.update(secs.to_le_bytes());
    }
    let key: [u8; 32] = hasher.finalize().into();
    images.fetch_keyed_with_limits(key, limits, move |max_bytes| {
        let file = std::fs::File::open(&path).map_err(|e| rune::ImageError(e.to_string()))?;
        if file.metadata().is_ok_and(|m| m.len() > max_bytes as u64) {
            return Err(rune::ImageError("TIFF image exceeds pixel budget".into()));
        }
        let mut bytes = Vec::new();
        file.take((max_bytes as u64).saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|e| rune::ImageError(e.to_string()))?;
        if bytes.len() > max_bytes {
            return Err(rune::ImageError("TIFF image exceeds pixel budget".into()));
        }
        decode_tiff_to_png(&bytes, max_source_side, max_source_pixels, target_max_side)
    })
}

fn is_heif(e: &Entry) -> bool {
    matches!(e.ext().as_deref(), Some("heic" | "heif"))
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
    let items: Vec<Entry> = pane.entries.iter().filter(|e| previewable(e) && (!selection || pane.selected.contains(&e.id))).cloned().collect();
    let Some(at) = items.iter().position(|e| e.id == cursor) else { return false };
    let images = items.iter().all(|e| e.kind() == Kind::Image);
    let lightbox = Lightbox {
        pane: p,
        loc: pane.loc.clone(),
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
    if is_tiff_bytes(&bytes) {
        let wide = too_wide(&imagesize::blob_size(&bytes));
        return if wide {
            decode_tiff_to_png(&bytes, 1 << 20, 1 << 30, Some(MAX_SIDE as u32))
        } else {
            decode_tiff_to_png(&bytes, MAX_SIDE as u32, (MAX_SIDE * MAX_SIDE) as u64, None)
        };
    }
    if (is_svg_item && crate::preview_svg::is_svg_bytes(&bytes)) || crate::preview_svg::is_svg_xml_bytes(&bytes) {
        return crate::preview_svg::rasterize_svg_png(&bytes, max_side, text_font, limits);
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

/// Asks for the file the preview is on: an image from its path on this computer, read from its
/// cloud or server via `ImageCache::fetch_keyed_with_limits`; a text file or a PDF read wherever
/// it is; a video or an audio file played. Before `setup` there's no decoder yet, nor a waker for
/// a read's answer (a scene): it waits, and `setup` asks again.
pub fn start(s: &mut State) {
    let seq = s.previews.latest.fetch_add(1, Ordering::Relaxed) + 1;
    let Some(lb) = &mut s.preview else { return };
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
    lb.transform.reset();
    lb.rotated_cache = (seq, [None, None, None]);
    lb.open_after_save = false;
    let e = lb.items[lb.at].clone();
    let loc = lb.loc.clone();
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
    let can_decode = decodes(&e) && !(s.previews.heif_unavailable && is_heif(&e));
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
                } else if is_tiff_path(&path) {
                    lb.shown = Shown::Image(load_tiff_file(
                        images,
                        path,
                        e.size.unwrap_or(0),
                        entry_modified_secs(&e),
                        MAX_SIDE as u32,
                        (MAX_SIDE * MAX_SIDE) as u64,
                        None,
                        ImageLimits::new(),
                    ));
                } else if crate::preview_svg::is_svg_path(&path) || crate::preview_svg::is_svg_entry(&e) {
                    let (side, scale) = VIEWPORT.with(Cell::get);
                    let max_side = (side * scale).round().clamp(1.0, 4096.0) as u32;
                    lb.shown = Shown::Image(crate::preview_svg::load_svg_file(
                        images,
                        path,
                        e.size.unwrap_or(0),
                        entry_modified_secs(&e),
                        max_side,
                        s.settings.font,
                        ImageLimits::new(),
                    ));
                } else {
                    let (side, scale) = VIEWPORT.with(Cell::get);
                    lb.shown = Shown::Image(images.file(path, side, scale));
                }
            }
        }
        Location::Drive { .. } | Location::DriveSearch(_) | Location::Server { .. } => {
            start_cloud_image(s, e, loc, seq);
        }
        Location::Mock(_) | Location::Computer => {}
    }
}

/// Reads text file `e` in `loc` on a thread and makes it ready to show as `form` there: the
/// answer comes as [`Msg::PreviewDoc`]. One over [`preview_text::CAP`] isn't read.
fn start_text(s: &mut State, e: Entry, form: Form, loc: Location, seq: u64) {
    let Some(lb) = &mut s.preview else { return };
    if e.size.is_some_and(|n| n > preview_text::CAP) {
        lb.shown = Shown::Failed(too_large(preview_text::CAP));
        return;
    }
    lb.shown = Shown::Loading;
    if s.previews.images.is_none() {
        return;
    }
    let (lang, latest, doing) = (preview_text::language(&e), s.previews.latest.clone(), t!("preview.read_the_file"));
    let ready = move |bytes: Result<Vec<u8>, String>| bytes.and_then(|b| preview_text::prepare(b, form, lang));
    match &loc {
        Location::Local(_) | Location::Found(_) => {
            let Some(path) = loc.local_path(&e) else { return };
            crate::background(s, move |emit| {
                let result = crate::catch_panic(doing, || ready(preview_text::read_file(&path, &latest, seq)));
                emit(Msg::PreviewDoc { seq, result });
            });
        }
        Location::Drive { .. } | Location::DriveSearch(_) => {
            let Some(email) = crate::actions::item_account(&loc, &e).map(str::to_string) else { return };
            let file = crate::actions::drive_file(&e);
            let work = move |d: &openexplorer_gdrive::Drive| ready(read_drive(d, &file, &latest, seq, preview_text::CAP));
            crate::drive_task(s, &email, doing, work, move |result| Msg::PreviewDoc { seq, result });
        }
        Location::Server { server, .. } => {
            let Some(path) = crate::servers::path_of(&loc, &e) else { return };
            let (pool, server) = (s.servers.pool.clone(), (**server).clone());
            crate::background(s, move |emit| {
                let result = crate::catch_panic(doing, || ready(read_server(&pool, &server, &path, &latest, seq, preview_text::CAP)));
                emit(Msg::PreviewDoc { seq, result });
            });
        }
        Location::Mock(_) | Location::Computer => return,
    }
    if let Some(lb) = &mut s.preview {
        lb.reading = true;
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
            #[cfg(windows)]
            let office = win_office_preview(crate::preview_office::OfficeSource::Local(path), s.waker.clone());
            #[cfg(not(windows))]
            let office = crate::preview_office::OfficePreview::new(crate::preview_office::OfficeSource::Local(path))
                .with_waker(s.waker.clone());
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
    let (latest, doing, ext) = (
        s.previews.latest.clone(),
        t!("preview.read_the_file"),
        e.ext().unwrap_or_default(),
    );
    match &loc {
        Location::Drive { .. } | Location::DriveSearch(_) => {
            let Some(email) = crate::actions::item_account(&loc, &e).map(str::to_string) else { return };
            let file = crate::actions::drive_file(&e);
            let work = move |d: &openexplorer_gdrive::Drive| {
                let bytes = read_drive(d, &file, &latest, seq, crate::preview_office::CAP)?;
                crate::preview_office::TempOfficeFile::write(seq, &ext, &bytes)
            };
            crate::drive_task(s, &email, doing, work, move |result| Msg::PreviewOffice { seq, result });
        }
        Location::Server { server, .. } => {
            let Some(path) = crate::servers::path_of(&loc, &e) else { return };
            let (pool, server) = (s.servers.pool.clone(), (**server).clone());
            crate::background(s, move |emit| {
                let result = crate::catch_panic(doing, || {
                    let bytes = read_server(&pool, &server, &path, &latest, seq, crate::preview_office::CAP)?;
                    crate::preview_office::TempOfficeFile::write(seq, &ext, &bytes)
                });
                emit(Msg::PreviewOffice { seq, result });
            });
        }
        Location::Local(_) | Location::Found(_) | Location::Mock(_) | Location::Computer => return,
    }
    if let Some(lb) = &mut s.preview {
        lb.reading = true;
    }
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
        Ok(temp) => {
            #[cfg(windows)]
            let office = win_office_preview(crate::preview_office::OfficeSource::Temp(temp), s.waker.clone());
            #[cfg(not(windows))]
            let office = crate::preview_office::OfficePreview::new(crate::preview_office::OfficeSource::Temp(temp))
                .with_waker(s.waker.clone());
            Shown::Office(Box::new(office))
        }
        Err(why) if why.is_empty() => Shown::Loading,
        Err(why) => Shown::Failed(why),
    };
}

/// Reads PDF `e` in `loc` on a thread, at most [`CAP`]: its bytes come as [`Msg::Preview`], and
/// [`arrived`] opens them. Never Windows' thumbnail.
fn start_pdf(s: &mut State, e: Entry, loc: Location, seq: u64) {
    let Some(lb) = &mut s.preview else { return };
    if e.size.is_some_and(|n| n > CAP) {
        lb.shown = Shown::Failed(too_large(CAP));
        return;
    }
    lb.shown = Shown::Loading;
    if s.previews.images.is_none() {
        return;
    }
    let (latest, doing) = (s.previews.latest.clone(), t!("preview.read_the_file"));
    match &loc {
        Location::Local(_) | Location::Found(_) => {
            let Some(path) = loc.local_path(&e) else { return };
            crate::background(s, move |emit| {
                let result = crate::catch_panic(doing, || preview_text::read_capped(&path, &latest, seq, CAP));
                emit(Msg::Preview { seq, result });
            });
        }
        Location::Drive { .. } | Location::DriveSearch(_) => {
            let Some(email) = crate::actions::item_account(&loc, &e).map(str::to_string) else { return };
            let file = crate::actions::drive_file(&e);
            let work = move |d: &openexplorer_gdrive::Drive| read_drive(d, &file, &latest, seq, CAP);
            crate::drive_task(s, &email, doing, work, move |result| Msg::Preview { seq, result });
        }
        Location::Server { server, .. } => {
            let Some(path) = crate::servers::path_of(&loc, &e) else { return };
            let (pool, server) = (s.servers.pool.clone(), (**server).clone());
            crate::background(s, move |emit| {
                let result = crate::catch_panic(doing, || read_server(&pool, &server, &path, &latest, seq, CAP));
                emit(Msg::Preview { seq, result });
            });
        }
        Location::Mock(_) | Location::Computer => return,
    }
    if let Some(lb) = &mut s.preview {
        lb.reading = true;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MediaPlan {
    Local,
    Stream(u64),
    Buffered,
    TooLarge,
}

fn is_google_doc(e: &Entry) -> bool {
    e.mime.as_deref().is_some_and(|m| m.starts_with("application/vnd.google-apps."))
}

/// Decides how video or audio file `e` in `loc` is opened: local path, on-demand range stream
/// (when over [`CAP`], sized, and supported by the provider), buffered into memory up to [`CAP`],
/// or refused as too large.
fn media_plan(e: &Entry, loc: &Location) -> MediaPlan {
    if matches!(loc, Location::Local(_) | Location::Found(_)) {
        return MediaPlan::Local;
    }
    let streamable = match loc {
        Location::Drive { .. } | Location::DriveSearch(_) => !is_google_doc(e),
        Location::Server { server, .. } => server.supports_stream(),
        Location::Local(_) | Location::Found(_) | Location::Mock(_) | Location::Computer => false,
    };
    match e.size {
        Some(len) if len > CAP && streamable => MediaPlan::Stream(len),
        Some(len) if len > CAP => MediaPlan::TooLarge,
        _ => MediaPlan::Buffered,
    }
}

#[cfg(test)]
type RangeReader = Arc<dyn Fn(u64, u64, &dyn Fn() -> bool) -> Result<Vec<u8>, String> + Send + Sync>;

#[derive(Clone)]
enum MediaRangeSource {
    Drive { drive: Arc<openexplorer_gdrive::Drive>, file: openexplorer_gdrive::DriveFile },
    Server { pool: Arc<openexplorer_remote::Pool>, server: openexplorer_remote::Server, path: String },
    #[cfg(test)]
    Custom(RangeReader),
}

struct BlockCache {
    entries: Vec<(u64, Arc<[u8]>)>,
    max_blocks: usize,
}

impl BlockCache {
    fn new(max_blocks: usize) -> Self {
        Self { entries: Vec::with_capacity(max_blocks), max_blocks }
    }

    fn get(&mut self, block: u64) -> Option<Arc<[u8]>> {
        let pos = self.entries.iter().position(|(idx, _)| *idx == block)?;
        let item = self.entries.remove(pos);
        let bytes = item.1.clone();
        self.entries.push(item);
        Some(bytes)
    }

    fn put(&mut self, block: u64, bytes: Arc<[u8]>) {
        if self.max_blocks == 0 {
            return;
        }
        if let Some(pos) = self.entries.iter().position(|(idx, _)| *idx == block) {
            self.entries.remove(pos);
        } else if self.entries.len() >= self.max_blocks {
            self.entries.remove(0);
        }
        self.entries.push((block, bytes));
    }
}

/// On-demand range-backed [`ByteStream`] for cloud and server media files over [`CAP`], with a
/// bounded block LRU cache and immediate cancellation when `latest != seq`.
struct RemoteMediaStream {
    source: MediaRangeSource,
    len: u64,
    mime: String,
    ext: String,
    latest: Arc<AtomicU64>,
    seq: u64,
    block_size: u64,
    cache: Mutex<BlockCache>,
}

impl std::fmt::Debug for RemoteMediaStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let cached = self.cache.lock().map(|c| c.entries.len()).unwrap_or(0);
        f.debug_struct("RemoteMediaStream")
            .field("len", &self.len)
            .field("mime", &self.mime)
            .field("ext", &self.ext)
            .field("seq", &self.seq)
            .field("block_size", &self.block_size)
            .field("cached_blocks", &cached)
            .finish()
    }
}

fn interrupted() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "")
}

impl RemoteMediaStream {
    fn new(source: MediaRangeSource, len: u64, ext: String, latest: Arc<AtomicU64>, seq: u64, block_size: u64, max_blocks: usize) -> Self {
        let mime = media_mime(&ext).to_string();
        Self { source, len, mime, ext, latest, seq, block_size: block_size.max(1), cache: Mutex::new(BlockCache::new(max_blocks)) }
    }

    fn for_drive(drive: Arc<openexplorer_gdrive::Drive>, file: openexplorer_gdrive::DriveFile, len: u64, ext: String, latest: Arc<AtomicU64>, seq: u64) -> Self {
        Self::new(MediaRangeSource::Drive { drive, file }, len, ext, latest, seq, STREAM_BLOCK, STREAM_CACHE_BLOCKS)
    }

    fn for_server(pool: Arc<openexplorer_remote::Pool>, server: openexplorer_remote::Server, path: String, len: u64, ext: String, latest: Arc<AtomicU64>, seq: u64) -> Self {
        Self::new(MediaRangeSource::Server { pool, server, path }, len, ext, latest, seq, STREAM_BLOCK, STREAM_CACHE_BLOCKS)
    }

    fn alive(&self) -> bool {
        self.latest.load(Ordering::Relaxed) == self.seq
    }

    fn cache_get(&self, block: u64) -> Option<Arc<[u8]>> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).get(block)
    }

    fn cache_put(&self, block: u64, bytes: Arc<[u8]>) {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).put(block, bytes);
    }

    fn fetch_block(&self, start: u64, end: u64) -> io::Result<Vec<u8>> {
        if !self.alive() {
            return Err(interrupted());
        }
        let keep_going = || self.latest.load(Ordering::Relaxed) == self.seq;
        let res = match &self.source {
            MediaRangeSource::Drive { drive, file } => drive.read_range(file, start, end, &keep_going),
            MediaRangeSource::Server { pool, server, path } => {
                let mut conn = pool
                    .take(server, || openexplorer_remote::store::secret(&server.id))
                    .map_err(|e| if !self.alive() { interrupted() } else { io::Error::other(e) })?;
                if !self.alive() {
                    conn.done();
                    return Err(interrupted());
                }
                let out = conn.read_range(path, self.seq, start, end, &keep_going);
                conn.done();
                out
            }
            #[cfg(test)]
            MediaRangeSource::Custom(f) => f(start, end, &keep_going),
        };
        res.map_err(|e| {
            if !self.alive() || e == openexplorer_remote::CANCELLED || e == openexplorer_gdrive::CANCELLED {
                interrupted()
            } else {
                io::Error::other(e)
            }
        })
    }
}

impl ByteStream for RemoteMediaStream {
    fn len(&self) -> u64 {
        self.len
    }

    fn mime(&self) -> &str {
        &self.mime
    }

    fn ext(&self) -> &str {
        &self.ext
    }

    fn read_at(&self, offset: u64, dst: &mut [u8]) -> io::Result<usize> {
        if !self.alive() {
            return Err(interrupted());
        }
        if dst.is_empty() || offset >= self.len {
            return Ok(0);
        }
        let target_end = offset.saturating_add(dst.len() as u64).min(self.len);
        let target_len = (target_end - offset) as usize;
        let mut cursor = offset;
        let mut written = 0usize;
        while cursor < target_end {
            if !self.alive() {
                return Err(interrupted());
            }
            let block_idx = cursor / self.block_size;
            let block_start = block_idx * self.block_size;
            let in_block = (cursor - block_start) as usize;
            let block = match self.cache_get(block_idx) {
                Some(b) => b,
                None => {
                    let block_end = (block_start + self.block_size).min(self.len);
                    let bytes = self.fetch_block(block_start, block_end)?;
                    if !self.alive() {
                        return Err(interrupted());
                    }
                    let arc: Arc<[u8]> = Arc::from(bytes);
                    self.cache_put(block_idx, arc.clone());
                    arc
                }
            };
            if in_block >= block.len() {
                break;
            }
            let take = (block.len() - in_block).min(target_len - written);
            dst[written..written + take].copy_from_slice(&block[in_block..in_block + take]);
            written += take;
            cursor += take as u64;
        }
        Ok(written)
    }
}

/// Plays video or audio file `e` in `loc`: one here from its path, whatever its size; one in a
/// cloud or on a server either streamed on demand when over [`CAP`] and supported by the provider,
/// or read into memory up to [`CAP`] (its bytes come as [`Msg::PreviewMedia`], and [`arrived_media`]
/// plays them). A format the system's player doesn't open, or one elsewhere over the cap without
/// streaming support, says why at once, nothing read.
fn start_media(s: &mut State, e: Entry, loc: Location, seq: u64) {
    let Some(lb) = &mut s.preview else { return };
    let plan = media_plan(&e, &loc);
    lb.shown = if !plays(&e) {
        Shown::Failed(t!("preview.no_preview_for_this_format").into())
    } else if plan == MediaPlan::TooLarge {
        Shown::Failed(too_large(CAP))
    } else {
        Shown::Loading
    };
    if !matches!(lb.shown, Shown::Loading) || s.previews.images.is_none() {
        return;
    }
    let Some(waker) = s.waker.clone() else { return };
    let (latest, doing, volume, muted) = (s.previews.latest.clone(), t!("preview.read_the_file"), lb.volume, lb.muted);
    match (&loc, plan) {
        (_, MediaPlan::Local) => {
            let Some(path) = loc.local_path(&e) else { return };
            let player = if e.kind() == Kind::Audio { Player::audio(path) } else { Player::file(path) };
            lb.shown = Shown::Media(play(player, waker, volume, muted));
            return;
        }
        (Location::Drive { .. } | Location::DriveSearch(_), MediaPlan::Stream(len)) => {
            let Some(email) = crate::actions::item_account(&loc, &e).map(str::to_string) else { return };
            let file = crate::actions::drive_file(&e);
            let ext = e.ext().unwrap_or_default();
            if let Some(drive) = s.drives.get(&email).cloned() {
                let stream = MediaStream::new(Arc::new(RemoteMediaStream::for_drive(drive, file, len, ext, latest, seq)));
                lb.shown = Shown::Media(play_stream(&e, stream, waker, volume, muted));
                return;
            }
            let account = crate::AccountRef::of(s, &email);
            crate::background(s, move |emit| {
                let result = account.open(emit).map(|drive| MediaStream::new(Arc::new(RemoteMediaStream::for_drive(drive, file, len, ext, latest, seq))));
                emit(Msg::PreviewStream { seq, result });
            });
        }
        (Location::Server { server, .. }, MediaPlan::Stream(len)) => {
            let Some(path) = crate::servers::path_of(&loc, &e) else { return };
            let ext = e.ext().unwrap_or_default();
            let stream = MediaStream::new(Arc::new(RemoteMediaStream::for_server(s.servers.pool.clone(), (**server).clone(), path, len, ext, latest, seq)));
            lb.shown = Shown::Media(play_stream(&e, stream, waker, volume, muted));
            return;
        }
        // The bytes go to the window's thread ready for the player: a copy of up to 64 MB
        // made here, not there.
        (Location::Drive { .. } | Location::DriveSearch(_), MediaPlan::Buffered) => {
            let Some(email) = crate::actions::item_account(&loc, &e).map(str::to_string) else { return };
            let file = crate::actions::drive_file(&e);
            let work = move |d: &openexplorer_gdrive::Drive| read_drive(d, &file, &latest, seq, CAP).map(Arc::<[u8]>::from);
            crate::drive_task(s, &email, doing, work, move |result| Msg::PreviewMedia { seq, result });
        }
        (Location::Server { server, .. }, MediaPlan::Buffered) => {
            let Some(path) = crate::servers::path_of(&loc, &e) else { return };
            let (pool, server) = (s.servers.pool.clone(), (**server).clone());
            crate::background(s, move |emit| {
                let result = crate::catch_panic(doing, || read_server(&pool, &server, &path, &latest, seq, CAP).map(Arc::<[u8]>::from));
                emit(Msg::PreviewMedia { seq, result });
            });
        }
        (Location::Local(_) | Location::Found(_) | Location::Mock(_) | Location::Computer, _) | (_, MediaPlan::TooLarge) => return,
    }
    if let Some(lb) = &mut s.preview {
        lb.reading = true;
    }
}

/// `player` started, at `volume` and `muted` (a video otherwise starts muted), telling `waker`
/// when it loads, ends or fails.
fn play(player: Player, waker: Waker, volume: f32, muted: bool) -> Player {
    player.set_volume(volume);
    player.set_muted(muted);
    player.set_waker(waker);
    player.play();
    player
}

fn play_stream(e: &Entry, stream: MediaStream, waker: Waker, volume: f32, muted: bool) -> Player {
    let player = if e.kind() == Kind::Audio { Player::audio_stream(stream) } else { Player::stream(stream) };
    play(player, waker, volume, muted)
}

/// What a read on a thread brought for video or audio file `seq`: its bytes, played from
/// memory, or why not. One for a file left behind is dropped.
pub fn arrived_media(s: &mut State, seq: u64, result: Result<Arc<[u8]>, String>) {
    let Some(lb) = &mut s.preview else { return };
    if lb.seq != seq {
        return;
    }
    let Some(waker) = s.waker.clone() else { return };
    lb.reading = false;
    let e = &lb.items[lb.at];
    let (volume, muted) = (lb.volume, lb.muted);
    lb.shown = match result {
        Ok(bytes) => {
            let ext = e.ext().unwrap_or_default();
            let stream = MediaStream::from_bytes(bytes, media_mime(&ext), ext);
            Shown::Media(play_stream(e, stream, waker, volume, muted))
        }
        Err(why) => Shown::Failed(why),
    };
}

/// What opening a streaming account brought for video or audio file `seq`: its stream, played on
/// demand, or why not. One for a file left behind is dropped.
pub fn arrived_stream(s: &mut State, seq: u64, result: Result<MediaStream, String>) {
    let Some(lb) = &mut s.preview else { return };
    if lb.seq != seq {
        return;
    }
    let Some(waker) = s.waker.clone() else { return };
    lb.reading = false;
    let e = &lb.items[lb.at];
    let (volume, muted) = (lb.volume, lb.muted);
    lb.shown = match result {
        Ok(stream) => Shown::Media(play_stream(e, stream, waker, volume, muted)),
        Err(why) => Shown::Failed(why),
    };
}

/// The video or audio file the preview shows.
fn player(s: &State) -> Option<&Player> {
    match &s.preview {
        Some(Lightbox { shown: Shown::Media(player), .. }) => Some(player),
        _ => None,
    }
}

/// Play, or pause: a press on the video, the audio file's card, or the bar's play button.
pub(crate) fn toggle_play(s: &mut State) {
    if let Some(player) = player(s) {
        if player.is_playing() { player.pause() } else { player.play() }
    }
}

/// To `seconds` in: to the nearest keyframe while a scrub bar is dragged, to the exact frame
/// once `done`.
pub(crate) fn seek(s: &mut State, seconds: f64, done: bool) {
    if let Some(player) = player(s) {
        if done { player.seek(seconds) } else { player.seek_fast(seconds) }
    }
}

/// Sound off, or back on at [`Lightbox::volume`].
pub(crate) fn toggle_mute(s: &mut State) {
    let Some(lb) = &mut s.preview else { return };
    lb.muted = !lb.muted;
    if !lb.muted && lb.volume <= 0.001 {
        lb.volume = 1.0;
    }
    if let Shown::Media(player) = &lb.shown {
        player.set_muted(lb.muted);
        if !lb.muted {
            player.set_volume(lb.volume);
        }
    }
}

/// Sound level from `0.0` (muted) to `1.0` (full).
pub(crate) fn set_volume(s: &mut State, volume: f32) {
    let Some(lb) = &mut s.preview else { return };
    let v = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { return };
    lb.muted = v <= 0.001;
    if !lb.muted {
        lb.volume = v;
    }
    if let Shown::Media(player) = &lb.shown {
        player.set_volume(v);
        player.set_muted(lb.muted);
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
    lb.shown = match result {
        Ok(doc) => Shown::Doc(doc),
        Err(e) => Shown::Failed(e),
    };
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
    if let Err(why) = doc.arrived(got, images) {
        lb.shown = Shown::Failed(why);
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
            lb.shown = shown;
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
    let Some(mut lb) = s.preview.take() else { return };
    if let Shown::Media(player) = &lb.shown {
        player.pause();
    }
    if let Shown::Office(office) = &mut lb.shown {
        office.cleanup();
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
    let Some(mut lb) = s.preview.take() else { return };
    if let Shown::Media(player) = &lb.shown {
        player.pause();
    }
    if let Shown::Office(office) = &mut lb.shown {
        office.cleanup();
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

/// The preview's keys, before its own (zoom and Esc): Space closes, Enter opens, Left and Right
/// step.
fn key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let m = ev.mods;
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

/// The keys while there's no picture to zoom: the preview's, then a text file's or a PDF's own
/// (scrolling and their size), then Esc.
fn waiting_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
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
        close(s, tx);
        return true;
    }
    false
}

/// What `poll` does for the preview: closes it once its pane moved to another folder, and sees a
/// decode land or a zoom glide step. Whether the view must be built again.
pub fn tick(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let Some(lb) = &mut s.preview else { return false };
    if s.panes[lb.pane].moves != lb.moves {
        close(s, tx);
        return true;
    }
    let mut changed = false;
    let image_error = if let Shown::Image(image) = &lb.shown
        && !lb.landed
        && image.is_ready()
    {
        lb.landed = true;
        changed = true;
        image.error().map(|e| (is_heif_unavailable(&e.0), is_over_budget(&e.0)))
    } else {
        None
    };
    if let Some((no_heif, over_budget)) = image_error {
        handle_image_error(s, no_heif, over_budget);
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
    if let Some(lb) = &mut s.preview
        && let Shown::Media(player) = &lb.shown
    {
        if matches!(player.state(), PlayerState::Failed(_)) {
            lb.shown = Shown::Failed(t!("preview.couldnt_play").into());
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
    changed
}

/// Whether Rune failed to decode a HEIF/HEIC image because system `libheif` isn't installed.
fn is_heif_unavailable(err: &str) -> bool {
    err.starts_with("HEIF/HEIC codec unavailable")
}

/// Whether Rune refused an image because its decoded or float-source buffer exceeds the pixel
/// budget (e.g. a 12/16 bpp OpenEXR under 8192 px a side but over 256 MiB).
fn is_over_budget(err: &str) -> bool {
    err.contains("exceeds pixel budget")
}

/// Replaces an image Rune couldn't decode: when `libheif` isn't installed (`no_heif`), remembers
/// that for the session, asks Windows' shell thumbnail for a local file, and elsewhere or in a
/// cloud says the format has no preview; otherwise a local file too wide or heavy for Rune is
/// scaled down or sent to Windows, or marked unreadable / too many pixels.
fn handle_image_error(s: &mut State, no_heif: bool, over_budget: bool) {
    if no_heif {
        s.previews.heif_unavailable = true;
    }
    let Some(lb) = &mut s.preview else { return };
    if no_heif {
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
    match &s.preview {
        Some(Lightbox { shown: Shown::Image(image), .. }) => image.is_ready(),
        Some(Lightbox { shown: Shown::Pdf(doc), pdf_zoom, .. }) => doc.settled(*pdf_zoom),
        Some(Lightbox { shown: Shown::Media(player), .. }) => !matches!(player.state(), PlayerState::Loading | PlayerState::Failed(_)),
        Some(Lightbox { shown: Shown::Office(_), .. }) => true,
        Some(Lightbox { shown: Shown::Shell(_), .. }) => false,
        Some(Lightbox { shown: Shown::Loading, reading, .. }) => !reading,
        _ => true,
    }
}

fn zoom_of(s: &mut State) -> &mut ImageZoom {
    &mut s.preview_zoom
}

/// "6,5 MB · 01/12/2026", with the type first when `kind` ("Arquivo HEIC · …").
fn facts(e: &Entry, kind: bool) -> String {
    let kind = kind.then(|| e.kind_label());
    kind.into_iter().chain(e.size.map(format_size)).chain(e.modified.map(format_date)).collect::<Vec<_>>().join(" · ")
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

#[allow(deprecated)]
fn transform_controls(k: &Kit, lb: &Lightbox, zoom: &ImageZoom, window: [f32; 2], natural: [f32; 2]) -> El {
    let is_fill = lb.transform.fill_mode && zoom.zoomed();
    let band_approx = 44.0 + (k.text_size(24.0) - 24.0).max(k.text_size(16.0) - 16.0);
    let (body, fitted) = zoom.measure(window, natural, band_approx);

    let ccw = crate::rules_ui::icon_btn(
        k,
        "image-preview-rotate-ccw".into(),
        &icons::ROTATE_CCW,
        t!("preview.rotate_left"),
        true,
        false,
        |s| rotate(s, -1),
    )
    .size(24.0, 24.0);
    let cw = crate::rules_ui::icon_btn(
        k,
        "image-preview-rotate-cw".into(),
        &icons::ROTATE_CW,
        t!("preview.rotate_right"),
        true,
        false,
        |s| rotate(s, 1),
    )
    .size(24.0, 24.0);
    let div = el().key("image-preview-transform-divider").size(1.0, 16.0).mx(2.0).fill(k.c.border_base);

    let (fill_glyph, fill_label) = if is_fill {
        (&icons::MINIMIZE_2, t!("preview.fit_to_window"))
    } else {
        (&icons::MAXIMIZE_2, t!("preview.fill_window"))
    };
    let fill_ink = if is_fill { k.c.text_accent } else { k.c.icon_muted };
    let mut fill_btn = row()
        .key("image-preview-fill-fit")
        .role("button")
        .label(fill_label.to_string())
        .help(fill_label.to_string())
        .size(24.0, 24.0)
        .center()
        .radius(7.0)
        .instant_changes()
        .transition_motion(rune::Anim::INSTANT, rune::Anim::INSTANT)
        .focusable(true)
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .cursor(Cursor::Pointer)
        .hover_fill(k.alpha(k.c.text_base, 0.08))
        .on_press(move |s: &mut State, tx: &mut Tx| toggle_fill(s, body, fitted, tx))
        .child(icon(fill_glyph, 15.0).color(fill_ink));
    if is_fill {
        fill_btn = fill_btn.fill(k.alpha(k.c.text_accent, if k.dark { 0.24 } else { 0.14 }));
    }

    let pill = row()
        .key("image-preview-transform-bar")
        .h(28.0)
        .padding(2.0)
        .gap(2.0)
        .center_y()
        .on_background_press(|_: &mut State| {})
        .child(ccw)
        .child(cw)
        .child(div)
        .child(fill_btn);
    ui::popup_surface(k, pill)
}

/// The preview over everything else in the main window, on the dialogs' scrim, in a window of
/// `window` points drawn at `scale` pixels a point.
pub fn layer(s: &State, k: &Kit, window: [f32; 2], scale: f32, layer: &mut Vec<El>) {
    let Some(lb) = &s.preview else { return };
    VIEWPORT.with(|v| v.set((window[0].max(window[1]), scale)));
    let e = &lb.items[lb.at];
    layer.push(el().key("image-preview-scrim").absolute(0.0, 0.0).w_full().h_full().fill(k.c.scrim).token_motion(k.motion.overlay).a11y_hidden());
    let ready = match &lb.shown {
        Shown::Image(image) if image.is_ready() && image.error().is_none() => {
            let active = active_image(lb, image);
            active.intrinsic_size().map(|natural| (active, natural))
        }
        _ => None,
    };
    let many = lb.items.len() >= 2;
    let mut body = if let Some((image, natural)) = ready {
        // The zoom bar on the header's white: only its fill changes, as the kit's radius
        // rounds the picture too.
        let mut bar = k.clone();
        bar.c.layer_01 = ui::popup_fill(k);
        let picture = el().key("image-preview-picture").pixels(image.pixels());
        let flank = transform_controls(k, lb, &s.preview_zoom, window, natural);
        let mut preview = Preview::new(zoom_of, natural, picture)
            .trailing(flank)
            .on_close(close)
            .on_key(key)
            .build(&s.preview_zoom, &bar, window, !s.settings.zoom_animated())
            .child(header(s, k, lb, e));
        if many {
            preview = preview.child(counter(k, lb, window, None, ZOOM_BAR_W));
        }
        preview
    } else if matches!(lb.shown, Shown::Doc(_)) {
        let level = format!("{}%", preview_text::LEVELS[lb.level.min(preview_text::LEVELS.len() - 1)]);
        let mut root = waiting_root(Some(preview_text::scroll_key(lb.seq)))
            .child(preview_text::sheet(s, k, doc, lb.seq, lb.level, wide(lb), window))
            .child(header(s, k, lb, e))
            .child(preview_text::zoom_bar(k, level, zoom_text, close));
        if many {
            root = root.child(counter(k, lb, window, None, ZOOM_BAR_W));
        }
        root
    } else if let Shown::Pdf(doc) = &lb.shown
        && doc.opened()
    {
        // The zoom's percent in this window, not the one the pages were last laid out in.
        preview_pdf::shown_in(window, scale);
        let level = format!("{}%", doc.percent(lb.pdf_zoom).round());
        let page = (doc.pages() >= 2).then(|| preview_pdf::page_chip(k, doc));
        let mut root = waiting_root(Some(preview_pdf::scroll_key(lb.seq)))
            .child(preview_pdf::pages(k, doc, lb.pdf_zoom, window, scale, s.waker.clone()))
            .child(header(s, k, lb, e))
            .child(preview_text::zoom_bar(k, level, zoom_pdf, close));
        if many || page.is_some() {
            root = root.child(counter(k, lb, window, page, ZOOM_BAR_W));
        }
        root
    } else if let Shown::Media(player) = &lb.shown {
        // A video draws even while it opens: it only opens once a frame draws it.
        let shown = if player.is_audio() { audio_card(k, e, player) } else { video(player) };
        let mut root = waiting_root(None).child(shown).child(header(s, k, lb, e)).child(media_bar(k, lb, player));
        if many {
            root = root.child(counter(k, lb, window, None, MEDIA_BAR_W));
        }
        root
    } else if let Shown::Office(office) = &lb.shown {
        let overlay_open = s.dialog.is_some()
            || s.compare.is_some()
            || s.licenses.is_some()
            || s.quit_asked
            || s.menu.is_some()
            || s.tree_menu.is_some()
            || s.popup.is_some()
            || s.view_menu_open
            || s.more_menu_open
            || s.view_mode_menu.is_some()
            || s.search_scope_menu.is_some()
            || s.tab_menu.is_some()
            || s.address_menu.is_some()
            || s.address_field_menu.is_some()
            || s.transfer_menu.is_some();
        match office.attach_once() {
            Ok(()) => {
                office.set_visible(!overlay_open);
                if !overlay_open {
                    office.sync_rect();
                }
                let host = if overlay_open {
                    el().key(format!("preview-office-{}", lb.seq)).w_full().h_full()
                } else {
                    el().key(format!("preview-office-{}", lb.seq)).w_full().h_full().native_view_under(office.view())
                };
                let sheet = col()
                    .key(format!("preview-office-card-{}", lb.seq))
                    .w_full()
                    .h_full()
                    .padding(8.0)
                    .on_background_press(|_: &mut State| {})
                    .child(host);
                #[cfg(windows)]
                let pins = (
                    Some(crate::win_preview::PREVIEW_PIN_LEFT),
                    Some(crate::win_preview::PREVIEW_PIN_TOP),
                    Some(crate::win_preview::PREVIEW_PIN_RIGHT),
                    Some(crate::win_preview::PREVIEW_PIN_BOTTOM),
                );
                #[cfg(not(windows))]
                let pins = (Some(44.0), Some(56.0), Some(44.0), Some(56.0));
                let card = ui::popup_surface(k, sheet).pin(pins.0, pins.1, pins.2, pins.3);
                let mut root = waiting_root(None).child(card).child(header(s, k, lb, e));
                if many {
                    root = root.child(counter(k, lb, window, None, 0.0));
                }
                root
            }
            Err(why) => waiting_root(None).child(fallback(k, e, &why, false)),
        }
    } else {
        let card = match &lb.shown {
            Shown::Image(image) if image.is_ready() => {
                let retry = matches!(lb.loc, Location::Drive { .. } | Location::DriveSearch(_) | Location::Server { .. });
                let msg = if retry {
                    image.error().map(|err| err.0.as_str()).filter(|m| !m.is_empty()).unwrap_or(t!("preview.couldnt_read_this_image"))
                } else {
                    t!("preview.couldnt_read_this_image")
                };
                fallback(k, e, msg, retry)
            }
            Shown::Loading | Shown::Shell(_) | Shown::Image(_) | Shown::Doc(_) | Shown::Pdf(_) | Shown::Media(_) | Shown::Office(_) => loading(k, e),
            Shown::Failed(why) => {
                let retry = matches!(lb.loc, Location::Drive { .. } | Location::DriveSearch(_) | Location::Server { .. });
                fallback(k, e, why, retry)
            }
        };
        waiting_root(None).child(card)
    };
    if many {
        body = body.child(arrow(k, true, lb.images, window)).child(arrow(k, false, lb.images, window));
    }
    layer.push(body);
}

/// The root while there's no picture to zoom (a text file, loading, or no preview): what Rune's
/// preview root does, with the same key, so the keys and focus work alike. The wheel anywhere
/// scrolls the text file's view keyed `scroll`, when there's one; else it does nothing.
fn waiting_root(scroll: Option<String>) -> El {
    let root = el()
        .key(image_zoom::KEY)
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .modal_tx(false, close)
        // A press on the backdrop closes it; the cards keep theirs.
        .on_background_press(close)
        .focusable(true)
        .no_focus_ring()
        .on_key(waiting_key);
    match scroll {
        Some(key) => root.wheel_scrolls(key),
        None => root.on_wheel(|_: &mut State, _, _: &mut Tx| true),
    }
}

/// The file's name and facts and Abrir, on a pop-up surface centred at the top; for a text
/// file or a PDF, the button for its width before Abrir.
#[allow(deprecated)]
fn header(s: &State, k: &Kit, lb: &Lightbox, e: &Entry) -> El {
    let words = row()
        .gap(8.0)
        .pr(6.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .child(ui::entry_icon(s, &lb.loc, e, 16.0))
        .child(text(shown(&e.name)).font(k.ty.text_small_medium).color(k.c.text_base).truncate().shrink().min_w(0.0).max_w(320.0))
        .child(text(facts(e, false)).font(k.ty.text_xsmall).color(k.c.text_muted));
    // The size Rune's zoom bar gives its own buttons: 24 pt high, close sides.
    let open = Button::new(t!("common.open")).icon(&icons::EXTERNAL_LINK).variant(ButtonVariant::Neutral).size(rune_kit::ButtonSize::Small).on_press(open_in_app).build(k).key("image-preview-open");
    let bar = row()
        .key("image-preview-header")
        .h(28.0)
        .pl(8.0)
        .pr(2.0)
        .gap(2.0)
        .center_y()
        .min_w(0.0)
        .on_background_press(|_: &mut State| {})
        .child(words)
        .child(el().size(1.0, 16.0).mx(2.0).fill(k.c.border_base));
    let bar = if can_export_webp(lb) {
        let copy_btn = crate::rules_ui::icon_btn(
            k,
            "image-preview-copy-webp".into(),
            &icons::M_COPY,
            t!("preview.copy_as_webp"),
            true,
            false,
            copy_as_webp,
        )
        .size(24.0, 24.0);
        let save_btn = row()
            .key("image-preview-save-webp")
            .role("button")
            .label(t!("preview.save_as_webp").to_string())
            .help(t!("preview.save_as_webp").to_string())
            .size(24.0, 24.0)
            .center()
            .radius(7.0)
            .instant_changes()
            .transition_motion(rune::Anim::INSTANT, rune::Anim::INSTANT)
            .focusable(true)
            .focus_ring(2.0, 1.0, k.c.border_focus)
            .cursor(Cursor::Pointer)
            .hover_fill(k.alpha(k.c.text_base, 0.08))
            .on_press(save_as_webp)
            .child(icon(&icons::DOWNLOAD, 15.0).color(k.c.icon_muted));
        bar.child(copy_btn).child(save_btn)
    } else {
        bar
    };
    let bar = if preview_text::form(e).is_some() || preview_pdf::is_pdf(e) {
        let wide = if preview_pdf::is_pdf(e) { lb.pdf_zoom == Zoom::Width } else { wide(lb) };
        let (glyph, label) = if wide { (&icons::FOLD_HORIZONTAL, t!("preview.reading_width")) } else { (&icons::UNFOLD_HORIZONTAL, t!("preview.full_width")) };
        bar.child(crate::rules_ui::icon_btn(k, "image-preview-width".into(), glyph, label, true, false, toggle_width).size(24.0, 24.0))
    } else {
        bar
    };
    let bar = bar.child(open);
    row().key("image-preview-top").pin(Some(EDGE), Some(EDGE), Some(EDGE), None).justify_center().child(ui::popup_surface(k, bar))
}

/// "3 of 12", left of the bottom bar of `bar_w` points and level with it (when there are
/// several files); then `page`, a PDF's page chip, when there's one.
fn counter(k: &Kit, lb: &Lightbox, window: [f32; 2], page: Option<El>, bar_w: f32) -> El {
    let right = window[0] / 2.0 + bar_w / 2.0 + 8.0;
    let mut chips = row().key("image-preview-count-row").pin(Some(0.0), None, Some(right), Some(EDGE)).justify_end().gap(8.0);
    if lb.items.len() >= 2 {
        let words = tr!("preview.position", at = lb.at + 1, total = lb.items.len());
        let chip = row()
            .key("image-preview-count")
            .h(28.0)
            .px(12.0)
            .center_y()
            .on_background_press(|_: &mut State| {})
            .child(text(words).font(k.ty.text_small.features("'tnum' 1")).color(k.c.text_muted));
        chips = chips.child(ui::popup_surface(k, chip));
    }
    chips.children(page)
}

/// The previous (`back`) or next file, on a chip at the window's side, named an image's when
/// they're all `images`.
fn arrow(k: &Kit, back: bool, images: bool, window: [f32; 2]) -> El {
    let label = match (back, images) {
        (true, true) => t!("preview.previous_image"),
        (true, false) => t!("preview.previous_file"),
        (false, true) => t!("preview.next_image"),
        (false, false) => t!("preview.next_file"),
    };
    let (key, glyph, by) = if back { ("image-preview-previous", &icons::CHEVRON_LEFT, -1) } else { ("image-preview-next", &icons::CHEVRON, 1) };
    let button = crate::rules_ui::icon_btn(k, key.into(), glyph, label, true, false, move |s: &mut State| step(s, by));
    let x = if back { 4.0 } else { window[0] - 4.0 - CHIP };
    let chip = row().key(format!("{key}-chip")).size(CHIP, CHIP).center().on_background_press(|_: &mut State| {}).child(button);
    ui::popup_surface(k, chip).absolute(x, ((window[1] - CHIP) / 2.0).max(0.0))
}

/// The name beside a spinner while the image comes.
fn loading(k: &Kit, e: &Entry) -> El {
    let card = row()
        .key("image-preview-loading")
        .h(44.0)
        .pl(16.0)
        .pr(18.0)
        .gap(10.0)
        .center_y()
        .min_w(0.0)
        .on_background_press(|_: &mut State| {})
        .child(Spinner::new().size(16.0).color(k.c.text_base).build(k))
        .child(text(shown(&e.name)).font(k.ty.text_small).color(k.c.text_base).truncate().shrink().min_w(0.0).max_w(480.0));
    col().key("image-preview-loading-area").pin(Some(EDGE), Some(44.0), Some(EDGE), Some(44.0)).center().child(ui::popup_surface(k, card))
}

/// `m:ss` (or `h:mm:ss` past an hour), rounded down to whole seconds.
fn format_media_time(seconds: f64) -> String {
    let total = if seconds.is_finite() { seconds.max(0.0).floor() as u64 } else { 0 };
    let hours = total / 3600;
    let mins = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 { format!("{hours}:{mins:02}:{secs:02}") } else { format!("{mins}:{secs:02}") }
}

/// What a press on the video or the audio file's card says it does: play, or pause.
fn play_label(player: &Player) -> &'static str {
    if player.is_playing() { t!("preview.pause") } else { t!("preview.play") }
}

/// The video, as large as it fits between the header and the bottom, and the arrows (where a
/// text file's sheet sits). A press on it plays or pauses.
fn video(player: &Player) -> El {
    el().key("preview-media-video")
        .pin(Some(44.0), Some(56.0), Some(44.0), Some(56.0))
        .video(player, SurfaceFit::Fit)
        .role("button")
        .label(play_label(player))
        .on_press(toggle_play)
}

/// Floating bottom bar shared by video and audio: play/pause, position scrub slider with tabular
/// timestamps, mute button, volume slider and close.
fn media_bar(k: &Kit, lb: &Lightbox, player: &Player) -> El {
    let playing = player.is_playing();
    let play_glyph = if playing { &icons::MEDIA_PAUSE } else { &icons::MEDIA_PLAY };
    let play_words = play_label(player);
    let play_btn = IconButton::new(play_glyph).variant(IconButtonVariant::Ghost).label(play_words).help(play_words).on_press(toggle_play).build(k).key("preview-media-play");

    let dur = player.duration().filter(|d| d.is_finite() && *d > 0.0);
    let pos = dur.map_or(0.0, |d| player.time().clamp(0.0, d));
    let elapsed_txt = format_media_time(pos);
    let total_txt = dur.map(format_media_time).unwrap_or_else(|| "--:--".into());
    let tnum = k.ty.text_xsmall.features("'tnum' 1");
    let elapsed = text(elapsed_txt.clone()).font(tnum).color(k.c.text_muted).px(4.0);
    let total = text(total_txt).font(tnum).color(k.c.text_muted).px(4.0);

    let scrub = Slider::new("preview-media-seek", pos as f32)
        .range(0.0..=dur.unwrap_or(1.0) as f32)
        .control_size(ControlSize::Small)
        .fill()
        .label(t!("preview.seek"))
        .hide_label()
        .value_text(elapsed_txt)
        .keyboard_step(5.0)
        .disabled(dur.is_none())
        .on_change(|s: &mut State, v, done| seek(s, f64::from(v), done))
        .build(k);
    let scrub_wrap = row().grow(1.0).min_w(80.0).center_y().child(scrub);

    let has_sound = player.has_sound().unwrap_or(true);
    let effective_vol = if !has_sound || lb.muted { 0.0 } else { lb.volume };
    let vol_glyph = if effective_vol <= 0.001 {
        &icons::VOLUME_OFF
    } else if effective_vol <= 0.5 {
        &icons::VOLUME_LOW
    } else {
        &icons::VOLUME_HIGH
    };
    let vol_label = if lb.muted { t!("preview.unmute") } else { t!("preview.mute") };
    let mute_btn = IconButton::new(vol_glyph)
        .variant(IconButtonVariant::Ghost)
        .label(vol_label)
        .help(vol_label)
        .disabled(!has_sound)
        .on_press(toggle_mute)
        .build(k)
        .key("preview-media-mute");
    let vol_slider = Slider::new("preview-media-volume", effective_vol)
        .range(0.0..=1.0)
        .control_size(ControlSize::Mini)
        .width(64.0)
        .label(t!("preview.volume"))
        .hide_label()
        .value_text(format!("{}%", (effective_vol * 100.0).round() as u32))
        .keyboard_step(0.1)
        .disabled(!has_sound)
        .on_change(|s: &mut State, v, _| set_volume(s, v))
        .build(k)
        .mr(2.0);

    let close_btn = IconButton::new(k.glyph.close).variant(IconButtonVariant::Ghost).label(rune::labels::label(rune::Label::Close)).on_press(close).build(k).key(rune_kit::image_zoom::CLOSE_KEY);

    let divider = |key: &'static str| el().key(key).size(1.0, 16.0).mx(2.0).fill(k.c.border_base);
    let bar = row()
        .key("image-preview-controls")
        .w(MEDIA_BAR_W)
        .h(28.0)
        .padding(2.0)
        .gap(2.0)
        .center_y()
        .radius(8.0)
        .fill(ui::popup_fill(k))
        .on_background_press(|_: &mut State| {})
        .child(play_btn)
        .child(elapsed)
        .child(scrub_wrap)
        .child(total)
        .child(divider("preview-media-divider-1"))
        .child(mute_btn)
        .child(vol_slider)
        .child(divider("image-preview-divider"))
        .child(close_btn);
    row().pin(Some(0.0), None, Some(0.0), Some(EDGE)).justify_center().child(k.elevate(bar, &k.elevation.floating))
}

/// Clean card for an audio file, paired with the shared bottom [`media_bar`]. A press on the card
/// plays or pauses.
fn audio_card(k: &Kit, e: &Entry, player: &Player) -> El {
    let (_, badge_fill, badge_ink) = crate::ui::tone(k, crate::ui::Tone::Orange);
    let playing = player.is_playing();
    let status = if playing { t!("preview.playing") } else { t!("preview.paused") };
    let dur = player.duration().filter(|d| d.is_finite() && *d > 0.0);
    let pill_text = if let Some(d) = dur {
        format!("{status} · {} / {}", format_media_time(player.time().clamp(0.0, d)), format_media_time(d))
    } else {
        status.to_string()
    };
    let pill = row()
        .h(22.0)
        .px(10.0)
        .center()
        .radius(11.0)
        .fill(if playing { badge_fill } else { k.c.layer_02 })
        .child(text(pill_text).font(k.ty.text_xsmall.features("'tnum' 1")).color(if playing { badge_ink } else { k.c.text_muted }));
    let badge = row().size(56.0, 56.0).center().radius(28.0).fill(badge_fill).child(icon(&icons::MUSIC, 26.0).color(badge_ink));
    let meta = facts(e, false);
    let mut card = col()
        .key("preview-media-audio")
        .w(320.0)
        .px(24.0)
        .py(24.0)
        .gap(10.0)
        .items_center()
        .role("button")
        .label(play_label(player))
        .cursor(Cursor::Pointer)
        .on_press(toggle_play)
        .child(badge)
        .child(text(shown(&e.name)).font(k.ty.text_small_medium).color(k.c.text_base).align(Align::Center).truncate().w_full().min_w(0.0));
    if !meta.is_empty() {
        card = card.child(text(meta).font(k.ty.text_xsmall).color(k.c.text_muted).align(Align::Center).truncate().w_full().min_w(0.0));
    }
    card = card.child(pill);
    col().key("preview-media-audio-area").pin(Some(EDGE), Some(56.0), Some(EDGE), Some(56.0)).center().child(ui::popup_surface(k, card))
}

/// No picture: the file, `why`, and a way to open it in its program (or retry a failed cloud fetch).
fn fallback(k: &Kit, e: &Entry, why: &str, retry: bool) -> El {
    let small = |words: String| text(words).font(k.ty.text_xsmall).color(k.c.text_muted).align(Align::Center).wrap().w_full().min_w(0.0);
    let open = Button::new(t!("preview.open_in_default_app")).variant(ButtonVariant::Neutral).control_size(ControlSize::Regular).on_press(open_in_app).build(k).key("image-preview-open");
    let mut actions = row().mt(16.0).gap(8.0);
    if retry {
        let retry_btn = Button::new(t!("common.retry"))
            .icon(&icons::REFRESH)
            .variant(ButtonVariant::Neutral)
            .control_size(ControlSize::Regular)
            .on_press(|s: &mut State| retry_image(s))
            .build(k)
            .key("image-preview-retry");
        actions = actions.child(retry_btn);
    }
    actions = actions.child(open);
    let glyph = if e.kind() == Kind::Audio {
        &icons::MUSIC
    } else if e.kind() == Kind::Video {
        &icons::FILM
    } else if preview_text::form(e).is_some() || preview_pdf::is_pdf(e) {
        &icons::FILE_TEXT
    } else {
        &icons::PICTURE
    };
    let card = col()
        .key("image-preview-fallback")
        .w(340.0)
        .px(24.0)
        .pt(24.0)
        .pb(20.0)
        .items_center()
        .on_background_press(|_: &mut State| {})
        .child(icon(glyph, 32.0).color(k.c.icon_muted))
        .child(text(shown(&e.name)).font(k.ty.text_small_medium).color(k.c.text_base).align(Align::Center).truncate().w_full().min_w(0.0).mt(12.0))
        .child(small(facts(e, true)))
        .child(small(why.to_string()).mt(2.0))
        .child(actions);
    col().key("image-preview-fallback-area").pin(Some(EDGE), Some(44.0), Some(EDGE), Some(44.0)).center().child(ui::popup_surface(k, card))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Pane;
    use crate::{init, pane_key};

    fn entry(name: &str) -> Entry {
        let is_dir = !name.contains('.');
        Entry { id: name.to_string(), name: name.to_string(), is_dir, size: Some(1), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None }
    }

    /// A state whose pane `p` lists `list` in the simulated drive, the cursor on `cursor`.
    fn state_on(p: usize, list: &[&str], cursor: &str) -> State {
        let mut s = init();
        s.panes[p] = Pane::new(Location::Mock(Vec::new()));
        s.panes[p].set_entries(Ok(list.iter().map(|n| entry(n)).collect()));
        s.panes[p].cursor = Some(cursor.into());
        s.panes[p].selected = [cursor.to_string()].into();
        s
    }

    fn press(s: &mut State, p: usize, k: Key) -> bool {
        crate::key(s, p, &KeyEvent { key: k, mods: Mods::default() }, &mut Tx::default())
    }

    fn space() -> Key {
        Key::Text(" ".into())
    }

    fn cursor(s: &State) -> &str {
        s.panes[0].cursor.as_deref().unwrap_or_default()
    }

    fn selected(s: &State) -> Vec<&str> {
        let pane = &s.panes[0];
        pane.entries.iter().filter(|e| pane.selected.contains(&e.id)).map(|e| e.id.as_str()).collect()
    }

    /// Space opens the preview on an image or a text file (text, code, Markdown, CSV), not on a
    /// folder, an archive or a program.
    #[test]
    fn space_opens_only_on_an_image_or_text() {
        let list = ["Fotos", "a.png", "b.txt", "c.rs", "d.md", "e.csv", "f.zip", "g.exe"];
        for not in ["Fotos", "f.zip", "g.exe"] {
            let mut s = state_on(0, &list, not);
            press(&mut s, 0, space());
            assert!(s.preview.is_none(), "{not} has no preview");
        }
        for yes in ["b.txt", "c.rs", "d.md", "e.csv"] {
            let mut s = state_on(0, &list, yes);
            assert!(press(&mut s, 0, space()));
            assert_eq!(s.preview.as_ref().map(|lb| lb.items.len()), Some(5), "{yes} opens, among the five with a preview");
        }
        let mut s = state_on(0, &list, "a.png");
        let shift = KeyEvent { key: space(), mods: Mods { shift: true, ..Mods::default() } };
        crate::key(&mut s, 0, &shift, &mut Tx::default());
        assert!(s.preview.is_none(), "Shift+Space doesn't open it");
        assert!(press(&mut s, 0, space()));
        assert!(s.preview.is_some(), "a.png opens");
    }

    /// The start of a PNG: its signature and the header chunk giving its size.
    fn png_head(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        b.extend(w.to_be_bytes());
        b.extend(h.to_be_bytes());
        b.extend([8, 6, 0, 0, 0]);
        b
    }

    /// An image with more pixels a side than Rune decodes whole goes to it to be scaled down;
    /// when that fails too, it says it's too large, not unreadable. One within the limit goes to
    /// the decoder as it is.
    #[test]
    fn too_many_pixels_says_so() {
        let mut s = state_on(0, &["big.png", "ok.png"], "big.png");
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(open(&mut s, 0));
        let seq = s.preview.as_ref().unwrap().seq;
        arrived(&mut s, seq, Ok(png_head(9000, 6000)));
        assert!(matches!(s.preview.as_ref().unwrap(), Lightbox { shown: Shown::Image(_), scaled: true, .. }));
        pump(&mut s);
        let too_many: String = t!("preview.too_many_pixels").into();
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if *why == too_many));
        // Opened again, one within the limit is decoded whole.
        start(&mut s);
        let seq = s.preview.as_ref().unwrap().seq;
        arrived(&mut s, seq, Ok(png_head(4000, 3000)));
        assert!(matches!(s.preview.as_ref().unwrap(), Lightbox { shown: Shown::Image(_), scaled: false, .. }));
        assert_eq!(undecoded(imagesize::blob_size(b"not an image")), t!("preview.couldnt_read_this_image"));
    }

    /// A state whose left pane lists folder `dir` here, the preview open on `name` with a decoder.
    fn opened_here(dir: PathBuf, name: &str) -> State {
        let mut s = init();
        s.panes[0] = Pane::new(Location::Local(dir));
        crate::load(&mut s, 0);
        s.panes[0].cursor = Some(name.into());
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(open(&mut s, 0), "Space opens on {name}");
        s
    }

    /// Runs `poll` until the preview has its answer: a picture decoded and seen by `tick`, or
    /// why there's none. Up to a minute: Windows' thumbnail of a large file takes a while, more
    /// with the other tests running.
    fn pump(s: &mut State) {
        for _ in 0..6000 {
            crate::poll(s, 0.0, &mut Tx::default());
            match &s.preview.as_ref().unwrap() {
                Lightbox { shown: Shown::Failed(_), .. } => return,
                Lightbox { shown: Shown::Image(_), landed: true, .. } => return,
                _ => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
        panic!("the preview never got its answer");
    }

    /// A file here with too many pixels: the decoder refuses it whole and scaled down, and the
    /// preview then says why from its header (on Windows, once Windows has no thumbnail of it
    /// either: this one is only a header).
    #[test]
    fn a_file_here_with_too_many_pixels_says_so() {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-big");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("big.png"), png_head(9000, 6000)).unwrap();
        let mut s = opened_here(dir, "big.png");
        pump(&mut s);
        let too_many: String = t!("preview.too_many_pixels").into();
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if *why == too_many));
        let lb = s.preview.as_ref().unwrap();
        assert!(lb.scaled, "Rune was asked to scale it down first");
        assert_eq!(lb.asked_shell, cfg!(windows));
    }

    /// A real 9000×6000 PNG, red on top and blue below: more pixels a side than Rune decodes whole.
    fn huge_png() -> Vec<u8> {
        let picture = image::RgbImage::from_fn(9000, 6000, |_, y| image::Rgb(if y < 3000 { [255, 0, 0] } else { [0, 0, 255] }));
        let mut png = Vec::new();
        picture.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        png
    }

    /// The preview shows [`huge_png`] scaled down by Rune to [`MAX_SIDE`] its long side, 3:2 as
    /// the file, upright and in its colours, without asking Windows.
    fn shows_huge_png_scaled(s: &State) {
        let Some(Lightbox { shown: Shown::Image(image), scaled: true, asked_shell: false, .. }) = &s.preview else { panic!("not scaled down by Rune") };
        assert!(image.error().is_none(), "{:?}", image.error());
        let (w, h, rgba) = image.to_rgba().expect("decoded");
        assert_eq!(w, MAX_SIDE as u32, "the long side, as wide as Rune draws");
        assert!(h.abs_diff(w * 2 / 3) <= 1, "3:2 as the file: {w}×{h}");
        let at = |x: u32, y: u32| &rgba[((y * w + x) * 4) as usize..][..4];
        assert_eq!(at(w / 2, h / 8), [255, 0, 0, 255], "red on top");
        assert_eq!(at(w / 2, h * 7 / 8), [0, 0, 255, 255], "blue below");
    }

    /// A GIF of two frames, 1×1 px: black, then white.
    fn two_frame_gif() -> Vec<u8> {
        let mut gif = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff".to_vec();
        gif.extend(b"\x21\xff\x0bNETSCAPE2.0\x03\x01\0\0\0");
        for pixel in [0x44, 0x4c] {
            gif.extend(b"\x21\xf9\x04\0\x0a\0\0\0\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02");
            gif.extend([pixel, 0x01, 0x00]);
        }
        gif.push(0x3b);
        gif
    }

    /// A small animation here or read from elsewhere decodes as it is, every frame: it isn't
    /// scaled down, which keeps only the first.
    #[test]
    fn a_small_animation_stays_animated() {
        let shows_animated = |s: &State| {
            let Some(Lightbox { shown: Shown::Image(image), scaled: false, .. }) = &s.preview else { panic!("not decoded as it is") };
            assert!(image.error().is_none(), "{:?}", image.error());
            assert!(image.is_animated(), "both frames");
        };
        let mut s = state_on(0, &["a.gif"], "a.gif");
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(open(&mut s, 0));
        let seq = s.preview.as_ref().unwrap().seq;
        arrived(&mut s, seq, Ok(two_frame_gif()));
        pump(&mut s);
        shows_animated(&s);

        let dir = std::env::temp_dir().join("openexplorer-preview-test-gif");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("a.gif"), two_frame_gif()).unwrap();
        let mut s = opened_here(dir, "a.gif");
        pump(&mut s);
        shows_animated(&s);
    }

    /// A 9000×6000 PNG here shows, scaled down.
    #[test]
    fn a_huge_png_here_shows_scaled_down() {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-huge");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("huge.png"), huge_png()).unwrap();
        let mut s = opened_here(dir, "huge.png");
        pump(&mut s);
        shows_huge_png_scaled(&s);
    }

    /// A file here that Windows' thumbnail was asked for first (over CAP, or a format Rune doesn't
    /// read): a thumbnail Rune refuses says why, and Rune doesn't read the file after it.
    #[test]
    fn a_refused_thumbnail_isnt_followed_by_reading_the_file() {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-refused-thumbnail");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("huge.png"), huge_png()).unwrap();
        let mut s = opened_here(dir, "huge.png");
        let images = s.previews.images.as_ref().unwrap();
        let lb = s.preview.as_mut().unwrap();
        lb.asked_shell = true;
        lb.landed = false;
        lb.shown = Shown::Image(images.load(b"not an image".to_vec()));
        pump(&mut s);
        let too_many: String = t!("preview.too_many_pixels").into();
        let lb = s.preview.as_ref().unwrap();
        assert!(!lb.scaled, "Rune read the file after the thumbnail");
        assert!(matches!(&lb.shown, Shown::Failed(why) if *why == too_many));
    }

    /// A 9000×6000 PNG read from a cloud or a server shows, scaled down.
    #[test]
    fn a_huge_png_from_elsewhere_shows_scaled_down() {
        let mut s = state_on(0, &["huge.png"], "huge.png");
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(open(&mut s, 0));
        let seq = s.preview.as_ref().unwrap().seq;
        arrived(&mut s, seq, Ok(huge_png()));
        pump(&mut s);
        shows_huge_png_scaled(&s);
    }

    /// Windows' thumbnail of a huge PNG, what shows when Rune can't scale an image down: upright
    /// and in its colours, at most [`SHELL_SIDE`] a side.
    #[cfg(windows)]
    #[test]
    fn windows_thumbnail_of_a_huge_png_is_upright() {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-shell");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("huge.png");
        std::fs::write(&path, huge_png()).unwrap();
        let started = std::time::Instant::now();
        let (w, h, rgba) = shell_thumbnail(&path, || true).expect("Windows has a thumbnail of a PNG");
        eprintln!("Windows' thumbnail of 9000×6000: {w}×{h} in {:?}", started.elapsed());
        assert_eq!(w.max(h), 3840, "the long side asked for");
        assert_eq!(w * 2, h * 3, "3:2 as the file");
        let at = |x: u32, y: u32| &rgba[((y * w + x) * 4) as usize..][..4];
        assert_eq!(at(w / 2, h / 8), [255, 0, 0, 255], "red on top");
        assert_eq!(at(w / 2, h * 7 / 8), [0, 0, 255, 255], "blue below");
    }

    /// Windows' thumbnail comes as RGBA with its width and height after: those that add up come
    /// back whole, the rest not at all.
    #[test]
    fn a_thumbnail_unpacks_only_when_its_sizes_add_up() {
        let packed = |w: u32, h: u32, px: usize| {
            let mut b: Vec<u8> = (0..px).map(|i| i as u8).collect();
            b.extend(w.to_le_bytes());
            b.extend(h.to_le_bytes());
            b
        };
        let (w, h, px) = unpack(packed(3, 2, 24)).expect("3×2 is 24 bytes");
        assert_eq!((w, h), (3, 2));
        assert_eq!(px, (0..24u8).collect::<Vec<_>>());
        assert!(unpack(packed(2, 3, 20)).is_none(), "too few pixels");
        assert!(unpack(packed(0, 3, 0)).is_none(), "no width");
        assert!(unpack(packed(u32::MAX, u32::MAX, 4)).is_none(), "sizes that overflow");
        assert!(unpack(vec![1, 2, 3]).is_none(), "shorter than the sizes");
    }

    /// A file here that only claims to be a HEIC (noise, the same each run): Rune's decoder tries
    /// it and refuses it as unreadable.
    #[test]
    fn a_broken_heic_here_has_no_preview() {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-heic");
        let _ = std::fs::create_dir_all(&dir);
        let noise: Vec<u8> = (0..4096u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        std::fs::write(dir.join("broken.heic"), noise).unwrap();
        let mut s = opened_here(dir, "broken.heic");
        pump(&mut s);
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if why == t!("preview.couldnt_read_this_image")));
    }

    /// A camera RAW shaped like a TIFF (as NEF and DNG are) never reaches Rune's decoder, which
    /// would read it as one: on Windows it goes to Windows, elsewhere it has no preview.
    #[test]
    fn a_raw_shaped_like_a_tiff_skips_the_decoder() {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-raw");
        let _ = std::fs::create_dir_all(&dir);
        let mut tiff = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(4, 2, image::Rgb([255, 0, 0])).write_to(&mut tiff, image::ImageFormat::Tiff).unwrap();
        for name in ["photo.nef", "photo.dng"] {
            std::fs::write(dir.join(name), tiff.get_ref()).unwrap();
            assert!(!decodes(&entry(name)), "{name}");
            let s = opened_here(dir.clone(), name);
            let shown = &s.preview.as_ref().unwrap().shown;
            if cfg!(windows) {
                assert!(matches!(shown, Shown::Shell(why) if why == t!("preview.no_preview_for_this_format")), "{name}");
            } else {
                assert!(matches!(shown, Shown::Failed(why) if why == t!("preview.no_preview_for_this_format")), "{name}");
            }
        }
    }

    /// A space while a name is being typed is part of the name: "a c" reaches "a c.png" past
    /// "a b.png", which the "a" had reached.
    #[test]
    fn a_space_in_a_typed_name_stays_in_it() {
        let mut s = state_on(0, &["a b.png", "a c.png"], "a b.png");
        s.panes[0].cursor = None;
        s.now = 10.0;
        press(&mut s, 0, Key::Text("a".into()));
        assert_eq!(cursor(&s), "a b.png");
        s.now = 10.2;
        press(&mut s, 0, space());
        assert!(s.preview.is_none(), "the space went to the name");
        s.now = 10.4;
        press(&mut s, 0, Key::Text("c".into()));
        assert_eq!(cursor(&s), "a c.png");
        // After the pause, Space opens it.
        s.now = 12.0;
        press(&mut s, 0, space());
        assert!(s.preview.is_some());
    }

    /// Procurar pasta's pane has no preview; the same list in the left pane has.
    #[test]
    fn procurar_pastas_pane_has_no_preview() {
        let mut s = state_on(PICKER_PANE, &["a.png"], "a.png");
        assert!(!open(&mut s, PICKER_PANE));
        assert!(s.preview.is_none());
        let mut s = state_on(0, &["a.png"], "a.png");
        assert!(open(&mut s, 0));
    }

    /// Without a selection the steps go through all the pane's images, in its order, coming
    /// round, and select each; in a selection of several only through the selected images,
    /// which stay selected.
    #[test]
    fn steps_follow_the_images_or_the_selection() {
        let list = ["a.png", "b.zip", "c.png", "d.jpg", "e.png"];
        let mut s = state_on(0, &list, "c.png");
        assert!(open(&mut s, 0));
        let mut tx = Tx::default();
        let mut go = |s: &mut State, k: Key| assert!(key(s, &KeyEvent { key: k, mods: Mods::default() }, &mut tx));
        go(&mut s, Key::Right);
        assert_eq!((cursor(&s), selected(&s)), ("d.jpg", vec!["d.jpg"]));
        go(&mut s, Key::Right);
        go(&mut s, Key::Right);
        assert_eq!((cursor(&s), selected(&s)), ("a.png", vec!["a.png"]), "round to the first");
        go(&mut s, Key::Right);
        assert_eq!(cursor(&s), "c.png", "b.zip has no preview");
        go(&mut s, Key::Left);
        go(&mut s, Key::Left);
        assert_eq!(cursor(&s), "e.png");

        let mut s = state_on(0, &list, "d.jpg");
        s.panes[0].selected = ["a.png", "d.jpg", "e.png"].map(String::from).into();
        assert!(open(&mut s, 0));
        go(&mut s, Key::Right);
        assert_eq!(cursor(&s), "e.png");
        go(&mut s, Key::Right);
        assert_eq!(cursor(&s), "a.png", "c.png isn't selected");
        assert_eq!(selected(&s), ["a.png", "d.jpg", "e.png"], "the selection stays");

        // The cursor outside the selection: all the images again.
        let mut s = state_on(0, &list, "c.png");
        s.panes[0].selected = ["a.png", "d.jpg"].map(String::from).into();
        assert!(open(&mut s, 0));
        go(&mut s, Key::Right);
        assert_eq!(cursor(&s), "d.jpg");
        go(&mut s, Key::Right);
        assert_eq!(cursor(&s), "e.png");
    }

    /// An answer for an image left behind is dropped; the one for the image shown lands.
    #[test]
    fn a_stale_answer_is_dropped() {
        let mut s = state_on(0, &["a.png", "b.png"], "a.png");
        assert!(open(&mut s, 0));
        let old = s.preview.as_ref().unwrap().seq;
        step(&mut s, 1);
        let seq = s.preview.as_ref().unwrap().seq;
        assert_ne!(old, seq);
        let failed = |s: &State| match &s.preview.as_ref().unwrap().shown {
            Shown::Failed(why) => Some(why.clone()),
            _ => None,
        };
        s.outbox.send(Msg::Preview { seq: old, result: Err("old".into()) }).unwrap();
        crate::poll(&mut s, 0.0, &mut Tx::default());
        assert_eq!(failed(&s), None);
        s.outbox.send(Msg::Preview { seq, result: Err("now".into()) }).unwrap();
        crate::poll(&mut s, 0.0, &mut Tx::default());
        assert_eq!(failed(&s).as_deref(), Some("now"));
    }

    /// A read goes on while its image is the latest and within the cap; a newer one, or one
    /// byte past the cap, stops it, and closing counts as newer.
    #[test]
    fn a_read_stops_when_newer_or_too_large() {
        let latest = AtomicU64::new(5);
        assert!(keep_going(&latest, 5, 0, CAP));
        assert!(keep_going(&latest, 5, CAP, CAP));
        assert!(!keep_going(&latest, 5, CAP + 1, CAP));
        assert_eq!(stopped(&latest, 5, CAP), too_large(CAP));
        // A text file's cap is its own, and so is what it says.
        let text = preview_text::CAP;
        assert!(keep_going(&latest, 5, text, text));
        assert!(!keep_going(&latest, 5, text + 1, text));
        assert_eq!(stopped(&latest, 5, text), tr!("preview.too_large", size = 4));
        latest.store(6, Ordering::Relaxed);
        assert!(!keep_going(&latest, 5, 10, CAP));
        assert_eq!(stopped(&latest, 5, CAP), "");
        let mut s = state_on(0, &["a.png"], "a.png");
        assert!(open(&mut s, 0));
        let seq = s.preview.as_ref().unwrap().seq;
        assert!(keep_going(&s.previews.latest, seq, 10, CAP));
        close(&mut s, &mut Tx::default());
        assert!(!keep_going(&s.previews.latest, seq, 10, CAP), "closed: the read stops");
    }

    /// Runs `poll` until the text file shown is ready or has no preview.
    fn pump_doc(s: &mut State) {
        for _ in 0..3000 {
            crate::poll(s, 0.0, &mut Tx::default());
            if matches!(&s.preview.as_ref().unwrap().shown, Shown::Doc(_) | Shown::Failed(_)) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the text file never came");
    }

    /// A folder here of a Rust file, a Markdown file, a text in Windows-1252, a binary file
    /// named as text and a text over the cap, made afresh.
    fn text_folder() -> PathBuf {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-text");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "fn main() {\n\tprintln!(\"oi\");\n}\n").unwrap();
        std::fs::write(dir.join("b.md"), "# Title\n\nSome *text*.\n").unwrap();
        std::fs::write(dir.join("c.txt"), b"a\xe7\xe3o\r\n").unwrap();
        std::fs::write(dir.join("d.log"), b"MZ\x90\0\x03\0\0\0\x04\0").unwrap();
        std::fs::write(dir.join("e.txt"), vec![b'a'; preview_text::CAP as usize + 1]).unwrap();
        dir
    }

    /// Text files here are read on a thread and shown: code as lines, Markdown formatted, a
    /// Windows-1252 text decoded; a binary one says it isn't text, and one over 4 MB that it's
    /// too large, without being read. None of them goes to Windows' thumbnail.
    #[test]
    fn text_files_here_open() {
        let dir = text_folder();
        let mut s = opened_here(dir.clone(), "a.rs");
        assert!(!settled(&s), "a capture waits for the read");
        pump_doc(&mut s);
        assert!(settled(&s));
        let lb = s.preview.as_ref().unwrap();
        assert!(!lb.asked_shell);
        let Shown::Doc(doc) = &lb.shown else { panic!("a.rs isn't shown") };
        assert_eq!((doc.rows(), doc.row(1)), (3, ("    println!(\"oi\");", 2)));

        let mut s = opened_here(dir.clone(), "b.md");
        pump_doc(&mut s);
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Doc(d) if d.formatted()));

        let mut s = opened_here(dir.clone(), "c.txt");
        pump_doc(&mut s);
        let Some(Lightbox { shown: Shown::Doc(doc), .. }) = &s.preview else { panic!("c.txt isn't shown") };
        assert_eq!(doc.row(0), ("ação", 1));

        let mut s = opened_here(dir.clone(), "d.log");
        pump_doc(&mut s);
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if why == t!("preview.this_file_isnt_text")));

        let s = opened_here(dir.clone(), "e.txt");
        let lb = s.preview.as_ref().unwrap();
        assert!(matches!(&lb.shown, Shown::Failed(why) if *why == tr!("preview.too_large", size = 4)), "said at once");
        assert!(!lb.reading && !lb.asked_shell, "nothing read, Windows not asked");
        // Read anyway (a file that grew since it was listed), it stops past the cap.
        let latest = AtomicU64::new(1);
        assert_eq!(preview_text::read_file(&dir.join("e.txt"), &latest, 1).err(), Some(tr!("preview.too_large", size = 4)));
        assert_eq!(preview_text::read_file(&dir.join("a.rs"), &latest, 1).map(|b| b.len()), Ok(31));
    }

    /// A step on before a text file's read came: the next file shows once read, never the one
    /// left behind nor an empty card for its read given up. A read for a file no longer wanted
    /// gives up with nothing to say.
    #[test]
    fn a_text_read_left_behind_is_dropped() {
        let files = [("a.rs".to_string(), "fn left_behind() {}\n".to_string()), ("b.md".to_string(), "# Next\n\nShown.\n".to_string())];
        let dir = folder("openexplorer-preview-test-stale", &files);
        let mut s = opened_here(dir.clone(), "a.rs");
        let left = s.preview.as_ref().unwrap().seq;
        step(&mut s, 1);
        assert_eq!(s.preview.as_ref().unwrap().items[s.preview.as_ref().unwrap().at].name, "b.md");
        for _ in 0..3000 {
            crate::poll(&mut s, 0.0, &mut Tx::default());
            match &s.preview.as_ref().unwrap().shown {
                Shown::Failed(why) => panic!("a card instead of b.md: {why:?}"),
                Shown::Doc(d) => assert!(d.formatted(), "a.rs's lines shown in b.md's place"),
                _ => {}
            }
            if settled(&s) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(settled(&s), "b.md never came");
        // a.rs's read, however late it comes back (its lines or its read given up), changes
        // nothing: the threads above may have answered in either order.
        arrived_doc(&mut s, left, preview_text::prepare(b"fn left_behind() {}\n".to_vec(), Form::Code, None));
        arrived_doc(&mut s, left, Err(String::new()));
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Doc(d) if d.formatted()));
        assert_eq!(preview_text::read_file(&dir.join("a.rs"), &AtomicU64::new(2), 1), Err(String::new()));
    }

    /// Code opens full width, Markdown and plain text at reading width. The header's button
    /// turns every text file the other way while the preview stays open, stepping included,
    /// and the next preview opens as the types say again.
    #[test]
    fn the_width_follows_the_type_until_chosen() {
        let list = ["a.rs", "b.md", "c.txt", "d.png"];
        let mut s = state_on(0, &list, "a.rs");
        assert!(open(&mut s, 0));
        let is_wide = |s: &State| wide(s.preview.as_ref().unwrap());
        assert!(is_wide(&s), "code opens wide");
        step(&mut s, 1);
        assert!(!is_wide(&s), "Markdown at reading width");
        step(&mut s, 1);
        assert!(!is_wide(&s), "plain text at reading width");
        toggle_width(&mut s);
        assert!(is_wide(&s));
        step(&mut s, -1);
        assert!(is_wide(&s), "Markdown wide too now");
        step(&mut s, -1);
        assert!(is_wide(&s));
        toggle_width(&mut s);
        assert!(!is_wide(&s), "and code narrow");
        close(&mut s, &mut Tx::default());
        s.panes[0].cursor = Some("a.rs".into());
        assert!(open(&mut s, 0));
        assert!(is_wide(&s), "closed and opened again: code wide again");
    }

    /// The text's size steps through the levels and stops at either end; 0 brings back 100%.
    #[test]
    fn the_text_size_steps_and_stops() {
        let mut s = state_on(0, &["a.rs"], "a.rs");
        assert!(open(&mut s, 0));
        let level = |s: &State| preview_text::LEVELS[s.preview.as_ref().unwrap().level];
        assert_eq!(level(&s), 100);
        zoom_text(&mut s, 1);
        assert_eq!(level(&s), 110);
        for _ in 0..20 {
            zoom_text(&mut s, 1);
        }
        assert_eq!(level(&s), 300);
        for _ in 0..20 {
            zoom_text(&mut s, -1);
        }
        assert_eq!(level(&s), 50);
        zoom_text(&mut s, 0);
        assert_eq!(level(&s), 100);
    }

    /// Once its pane goes to another folder, the preview closes: Abrir would act there.
    #[test]
    fn it_closes_when_the_pane_moves_on() {
        let mut s = state_on(0, &["a.png"], "a.png");
        assert!(open(&mut s, 0));
        assert!(!tick(&mut s, 0.0, &mut Tx::default()));
        assert!(s.preview.is_some(), "still there");
        s.panes[0].go(Location::Mock(vec!["Fotos".into()]));
        assert!(tick(&mut s, 0.0, &mut Tx::default()));
        assert!(s.preview.is_none());
    }

    /// Formats this build can't decode go straight to why, nothing read.
    #[test]
    fn dng_has_no_preview() {
        let mut s = state_on(0, &["IMG_2041.DNG", "b.png"], "IMG_2041.DNG");
        assert!(open(&mut s, 0));
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if why == t!("preview.no_preview_for_this_format")));
    }

    /// When system `libheif` is missing (`HeifError::CodecUnavailable`), `tick` asks Windows for
    /// a shell thumbnail on a local file (if not yet asked) and says the format has no preview
    /// elsewhere or on a cloud/server file.
    #[test]
    fn heic_without_libheif_falls_back_cleanly() {
        assert!(is_heif_unavailable("HEIF/HEIC codec unavailable: could not load system libheif"));
        assert!(!is_heif_unavailable("HEIF/HEIC decode failed: corrupt bitstream"));

        // Local file: on Windows it asks the shell thumbnail once; elsewhere it fails with
        // no_preview_for_this_format.
        let dir = std::env::temp_dir().join("openexplorer-preview-test-no-libheif");
        let _ = std::fs::create_dir_all(&dir);
        let heic_ftyp = b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00mif1heic";
        std::fs::write(dir.join("photo.heic"), heic_ftyp).unwrap();
        let mut s = opened_here(dir.clone(), "photo.heic");
        handle_image_error(&mut s, true, false);
        assert!(s.previews.heif_unavailable, "remembered for the session");
        let lb = s.preview.as_ref().unwrap();
        let expected: String = t!("preview.no_preview_for_this_format").into();
        if cfg!(windows) {
            assert!(lb.asked_shell);
            assert!(matches!(&lb.shown, Shown::Shell(why) if *why == expected));
            // Second failure after shell already asked falls through to Failed, never looping.
            handle_image_error(&mut s, true, false);
            assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if *why == expected));
        } else {
            assert!(!lb.asked_shell);
            assert!(matches!(&lb.shown, Shown::Failed(why) if *why == expected));
        }

        // Cloud / remote file (no local path): always Failed with no_preview_for_this_format, and
        // once `heif_unavailable` is remembered, subsequent `start()` skips loading/downloading.
        let mut s = state_on(0, &["photo.heic", "next.heif"], "photo.heic");
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(open(&mut s, 0));
        let seq = s.preview.as_ref().unwrap().seq;
        arrived(&mut s, seq, Ok(heic_ftyp.to_vec()));
        handle_image_error(&mut s, true, false);
        assert!(s.previews.heif_unavailable);
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if *why == expected));
        step(&mut s, 1);
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if *why == expected));

        // Subsequent local HEIC once `heif_unavailable` is set goes straight to shell/failed
        // without asking Rune to read the file again.
        let mut s2 = init();
        s2.previews.heif_unavailable = true;
        s2.panes[0] = Pane::new(Location::Local(dir.clone()));
        crate::load(&mut s2, 0);
        s2.panes[0].cursor = Some("photo.heic".into());
        assert!(open(&mut s2, 0));
        let lb2 = s2.preview.as_ref().unwrap();
        if cfg!(windows) {
            assert!(lb2.asked_shell);
            assert!(matches!(&lb2.shown, Shown::Shell(why) if *why == expected));
        } else {
            assert!(!lb2.asked_shell);
            assert!(matches!(&lb2.shown, Shown::Failed(why) if *why == expected));
        }

        // End-to-end through `tick()` when `libheif` is not installed on this machine.
        let probe = s.previews.images.as_ref().unwrap().load(heic_ftyp.to_vec());
        let _ = probe.wait();
        if probe.error().is_some_and(|e| is_heif_unavailable(&e.0)) {
            let mut s = state_on(0, &["photo.heic"], "photo.heic");
            s.previews.start(ImageCache::new(Arc::new(|| {})));
            assert!(open(&mut s, 0));
            let seq = s.preview.as_ref().unwrap().seq;
            arrived(&mut s, seq, Ok(heic_ftyp.to_vec()));
            pump(&mut s);
            assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if *why == expected));

            let mut s = opened_here(dir.clone(), "photo.heic");
            pump(&mut s);
            let lb = s.preview.as_ref().unwrap();
            assert_eq!(lb.asked_shell, cfg!(windows));
            assert!(matches!(&lb.shown, Shown::Failed(why) if *why == expected));
        }
    }

    /// `bytes` as Space previews them, decoded: as file `name` in a folder here, and as the
    /// bytes of one in a cloud. The two come out alike.
    fn previewed(name: &str, bytes: &[u8]) -> Image {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-formats");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join(name), bytes).unwrap();
        let mut s = init();
        s.panes[0] = Pane::new(Location::Local(dir));
        crate::load(&mut s, 0);
        s.panes[0].cursor = Some(name.into());
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(open(&mut s, 0), "Space opens on {name}");
        let Some(Lightbox { shown: Shown::Image(here), .. }) = &s.preview else { panic!("{name} isn't decoding") };
        let here = here.clone();
        here.wait().unwrap_or_else(|e| panic!("{name} here: {e:?}"));

        let mut s = state_on(0, &[name], name);
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(open(&mut s, 0));
        let seq = s.preview.as_ref().unwrap().seq;
        arrived(&mut s, seq, Ok(bytes.to_vec()));
        let Some(Lightbox { shown: Shown::Image(cloud), .. }) = &s.preview else { panic!("{name} isn't decoding") };
        cloud.wait().unwrap_or_else(|e| panic!("{name} from a cloud: {e:?}"));
        assert_eq!(here.to_rgba(), cloud.to_rgba(), "{name}");
        here
    }

    /// The colours of a decoded image's rows, a letter a pixel: R, G, B or W(hite).
    fn colours(image: &Image) -> Vec<String> {
        let (w, _, rgba) = image.to_rgba().expect("decoded");
        let letter = |p: &[u8]| match (p[0] > 128, p[1] > 128, p[2] > 128) {
            (true, false, false) => 'R',
            (false, true, false) => 'G',
            (false, false, true) => 'B',
            (true, true, true) => 'W',
            _ => '?',
        };
        rgba.chunks(w as usize * 4).map(|row| row.chunks(4).map(letter).collect()).collect()
    }

    /// The 4×2 picture the JPEG XL and TIFF tests use, its top half red and green, its bottom
    /// half blue and white.
    const FOUR_BY_TWO: [&str; 2] = ["RRGG", "BBWW"];

    /// A tiny uncompressed little-endian RGBA TIFF (`samples = 4`), optionally declaring fake
    /// dimensions/float bits for budget tests or EXIF Orientation tag `274`.
    fn raw_tiff_bytes(w: u32, h: u32, bits_per_sample: u16, sample_format: Option<u16>, orientation: Option<u16>, pixels: &[u8]) -> Vec<u8> {
        let mut entries: Vec<(u16, u16, u32, u32)> = vec![
            (256, 4, 1, w),
            (257, 4, 1, h),
            (258, 3, 1, u32::from(bits_per_sample)),
            (259, 3, 1, 1), // uncompressed
            (262, 3, 1, 2), // RGB
        ];
        if let Some(o) = orientation {
            entries.push((274, 3, 1, u32::from(o)));
        }
        entries.push((277, 3, 1, 4)); // SamplesPerPixel = 4 (RGBA)
        let data_off_placeholder_idx = entries.len();
        entries.push((273, 4, 1, 0)); // StripOffsets
        entries.push((278, 4, 1, h)); // RowsPerStrip
        entries.push((279, 4, 1, pixels.len() as u32));
        if let Some(fmt) = sample_format {
            entries.push((339, 3, 1, u32::from(fmt)));
        }
        entries.sort_by_key(|e| e.0);
        let ifd_start = 8u32;
        let pixel_off = ifd_start + 2 + (entries.len() as u32) * 12 + 4;
        for e in &mut entries {
            if e.0 == 273 {
                e.3 = pixel_off;
            }
        }
        let _ = data_off_placeholder_idx;
        let mut out = Vec::with_capacity(pixel_off as usize + pixels.len());
        out.extend_from_slice(b"II\x2A\0");
        out.extend_from_slice(&ifd_start.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for (tag, ty, cnt, val) in entries {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&ty.to_le_bytes());
            out.extend_from_slice(&cnt.to_le_bytes());
            out.extend_from_slice(&val.to_le_bytes());
        }
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(pixels);
        out
    }

    /// A TIFF decodes (Rune's own `image` reads only PNG, JPEG, GIF, WebP, BMP and ICO), respects
    /// EXIF orientation, downscales when `target_max_side` is smaller, and rejects over-budget
    /// TIFFs with `is_over_budget`.
    #[test]
    fn a_tiff_decodes() {
        let pixels = |x: u32, y: u32| image::Rgb(match (x < 2, y == 0) {
            (true, true) => [255, 0, 0],
            (false, true) => [0, 255, 0],
            (true, false) => [0, 0, 255],
            (false, false) => [255, 255, 255],
        });
        let mut tiff = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_fn(4, 2, pixels).write_to(&mut tiff, image::ImageFormat::Tiff).unwrap();
        let image = previewed("a.tif", tiff.get_ref());
        assert_eq!(image.intrinsic_size(), Some([4.0, 2.0]));
        assert_eq!(colours(&image), FOUR_BY_TWO);

        // Downscaling: an 8x4 TIFF shrunk to target_max_side = 4 comes out as 4x2.
        let mut big = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(8, 4, image::Rgb([10, 200, 30])).write_to(&mut big, image::ImageFormat::Tiff).unwrap();
        let png = decode_tiff_to_png(big.get_ref(), MAX_SIDE as u32, (MAX_SIDE * MAX_SIDE) as u64, Some(4)).unwrap();
        let (dw, dh, _) = rune::image::png_rgba_bytes(&png).unwrap();
        assert_eq!((dw, dh), (4, 2));

        // EXIF orientation 6 (Rotate90): 2x4 portrait input becomes 4x2 landscape, first row red.
        let mut orient_px = Vec::with_capacity(2 * 4 * 4);
        for y in 0..4u32 {
            for _x in 0..2u32 {
                orient_px.extend_from_slice(if y == 0 { &[255, 0, 0, 255] } else { &[0, 0, 255, 255] });
            }
        }
        let oriented = raw_tiff_bytes(2, 4, 8, None, Some(6), &orient_px);
        let oriented_png = decode_tiff_to_png(&oriented, MAX_SIDE as u32, (MAX_SIDE * MAX_SIDE) as u64, None).unwrap();
        let (ow, oh, orgba) = rune::image::png_rgba_bytes(&oriented_png).unwrap();
        assert_eq!((ow, oh), (4, 2));
        assert_eq!(&orgba[0..4], &[0, 0, 255, 255], "bottom row rotates to top-left");
        assert_eq!(&orgba[(3 * 4)..(3 * 4 + 4)], &[255, 0, 0, 255], "top row rotates to top-right");

        // Allocation bomb guard: 8192x8192 32-bit float RGBA (1 GiB total_bytes) fails without
        // allocating, and maps to `is_over_budget`.
        let bomb = raw_tiff_bytes(8192, 8192, 32, Some(3), None, &[0u8; 16]);
        let err = decode_tiff_to_png(&bomb, MAX_SIDE as u32, (MAX_SIDE * MAX_SIDE) as u64, None).unwrap_err();
        assert!(is_over_budget(&err.0), "unexpected error: {}", err.0);

        // `image::ImageError::Limits` from exceeding `max_source_side` maps to `is_over_budget`.
        let side_err = decode_tiff_to_png(&oriented, 2, 1 << 30, None).unwrap_err();
        assert!(is_over_budget(&side_err.0), "unexpected side limit error: {}", side_err.0);
    }

    fn tiff_with_ifd(mut entries: Vec<(u16, u16, u32, u32)>, offset_tag: u16, payload: &[u8], extra: Option<(u16, &[u8])>) -> Vec<u8> {
        entries.sort_by_key(|e| e.0);
        let ifd_start = 8u32;
        let extra_off = ifd_start + 2 + (entries.len() as u32) * 12 + 4;
        let extra_len = extra.map_or(0u32, |(_, b)| b.len() as u32);
        let payload_off = extra_off + extra_len;
        for e in &mut entries {
            if let Some((tag, _)) = extra
                && e.0 == tag
            {
                e.3 = extra_off;
            } else if e.0 == offset_tag {
                e.3 = payload_off;
            }
        }
        let mut out = Vec::with_capacity(payload_off as usize + payload.len());
        out.extend_from_slice(b"II\x2A\0");
        out.extend_from_slice(&ifd_start.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for (tag, ty, cnt, val) in entries {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&ty.to_le_bytes());
            out.extend_from_slice(&cnt.to_le_bytes());
            out.extend_from_slice(&val.to_le_bytes());
        }
        out.extend_from_slice(&0u32.to_le_bytes());
        if let Some((_, bytes)) = extra {
            out.extend_from_slice(bytes);
        }
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn a_tiff_tile_and_jpeg_bomb_is_rejected() {
        // 1. 1x1 tiled TIFF declaring TileWidth = u32::MAX with FloatingPoint predictor: must be
        // rejected before tiff-0.11.3 allocates chunk_row_bytes.
        let tile_bomb = tiff_with_ifd(
            vec![
                (256, 4, 1, 1),        // ImageWidth
                (257, 4, 1, 1),        // ImageLength
                (258, 3, 1, 32),       // BitsPerSample
                (259, 3, 1, 1),        // Compression = None
                (262, 3, 1, 2),        // Photometric = RGB
                (277, 3, 1, 4),        // SamplesPerPixel
                (317, 3, 1, 3),        // Predictor = FloatingPoint
                (322, 4, 1, u32::MAX), // TileWidth
                (323, 4, 1, 1),        // TileLength
                (324, 4, 1, 0),        // TileOffsets
                (325, 4, 1, 16),       // TileByteCounts
                (339, 3, 1, 3),        // SampleFormat = IEEEFP
            ],
            324,
            &[0u8; 16],
            None,
        );
        let err = decode_tiff_to_png(&tile_bomb, 1 << 20, 1 << 30, None).unwrap_err();
        assert!(is_over_budget(&err.0), "tile bomb error: {}", err.0);

        // 2. 16x16 ModernJPEG TIFF whose strip holds a JPEG SOF0 declaring 16384x16384: must be
        // rejected before zune_jpeg allocates a full 16K frame buffer.
        let jpeg_strip: [u8; 23] = [
            0xFF, 0xD8, // SOI
            0xFF, 0xC0, 0x00, 0x11, 0x08, 0x40, 0x00, 0x40, 0x00, 0x03, // SOF0: 16384x16384, 3 comps
            1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, //
            0xFF, 0xD9, // EOI
        ];
        let jpeg_bomb = tiff_with_ifd(
            vec![
                (256, 4, 1, 16), // ImageWidth
                (257, 4, 1, 16), // ImageLength
                (258, 3, 1, 8),  // BitsPerSample
                (259, 3, 1, 7),  // Compression = ModernJPEG
                (262, 3, 1, 2),  // Photometric = RGB
                (273, 4, 1, 0),  // StripOffsets
                (277, 3, 1, 3),  // SamplesPerPixel
                (278, 4, 1, 16), // RowsPerStrip
                (279, 4, 1, jpeg_strip.len() as u32),
            ],
            273,
            &jpeg_strip,
            None,
        );
        let err = decode_tiff_to_png(&jpeg_bomb, 1 << 20, 1 << 30, None).unwrap_err();
        assert!(is_over_budget(&err.0), "modern-jpeg bomb error: {}", err.0);

        // 3. Valid 4000x3000 single-strip 8-bit RGB TIFF (RowsPerStrip = u32::MAX, > 8.38 MP) passes preflight.
        let large_strip_hdr = tiff_with_ifd(
            vec![
                (256, 4, 1, 4000),     // ImageWidth
                (257, 4, 1, 3000),     // ImageLength
                (258, 3, 1, 8),        // BitsPerSample
                (259, 3, 1, 1),        // Compression = None
                (262, 3, 1, 2),        // Photometric = RGB
                (273, 4, 1, 0),        // StripOffsets
                (277, 3, 1, 3),        // SamplesPerPixel
                (278, 4, 1, u32::MAX), // RowsPerStrip
                (279, 4, 1, 4),        // StripByteCounts
            ],
            273,
            &[0u8; 4],
            None,
        );
        assert!(preflight_tiff(&large_strip_hdr, MAX_SIDE as u32, (MAX_SIDE * MAX_SIDE) as u64).is_ok());

        // 4. 8192x1 TIFF declaring SamplesPerPixel = 65535 + BitsPerSample = 32: must be rejected before
        // tiff-0.11.3 allocates chunk_row_bytes.
        let spp_bomb = tiff_with_ifd(
            vec![
                (256, 4, 1, 8192),  // ImageWidth
                (257, 4, 1, 1),     // ImageLength
                (258, 3, 1, 32),    // BitsPerSample
                (259, 3, 1, 1),     // Compression = None
                (262, 3, 1, 2),     // Photometric = RGB
                (273, 4, 1, 0),     // StripOffsets
                (277, 3, 1, 65535), // SamplesPerPixel
                (278, 4, 1, 1),     // RowsPerStrip
                (279, 4, 1, 16),    // StripByteCounts
                (317, 3, 1, 3),     // Predictor = FloatingPoint
                (339, 3, 1, 3),     // SampleFormat = IEEEFP
            ],
            273,
            &[0u8; 16],
            None,
        );
        let err = decode_tiff_to_png(&spp_bomb, MAX_SIDE as u32, (MAX_SIDE * MAX_SIDE) as u64, None).unwrap_err();
        assert!(is_over_budget(&err.0), "samples-per-pixel bomb error: {}", err.0);

        // 5. 16x16 ModernJPEG TIFF where JPEGTables opens an APP0 (len=26) that swallows a decoy
        // 16x16 SOF0+SOS in the spliced strip prefix before revealing a 16384x16384 SOF0.
        let tables: [u8; 8] = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x1A, 0xFF, 0xD9];
        let mut splice_strip = Vec::new();
        splice_strip.extend_from_slice(&[0xFF, 0xD8]); // SOI stripped by tiff-0.11.3
        // 24 bytes consumed as payload of JPEGTables' APP0 (len 26 = 2 length bytes + 24 payload bytes):
        splice_strip.extend_from_slice(&[
            0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x10, 0x00, 0x10, 0x03, // decoy 16x16 SOF0 (19 bytes)
            1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, //
            0xFF, 0xDA, 0x00, 0x02, 0x00, // decoy SOS + padding = 24 bytes total
        ]);
        // Hidden real SOF0: 16384x16384.
        splice_strip.extend_from_slice(&jpeg_strip[2..]);
        let splice_bomb = tiff_with_ifd(
            vec![
                (256, 4, 1, 16), // ImageWidth
                (257, 4, 1, 16), // ImageLength
                (258, 3, 1, 8),  // BitsPerSample
                (259, 3, 1, 7),  // Compression = ModernJPEG
                (262, 3, 1, 2),  // Photometric = RGB
                (273, 4, 1, 0),  // StripOffsets
                (277, 3, 1, 3),  // SamplesPerPixel
                (278, 4, 1, 16), // RowsPerStrip
                (279, 4, 1, splice_strip.len() as u32),
                (347, 7, tables.len() as u32, 0), // JPEGTables
            ],
            273,
            &splice_strip,
            Some((347, &tables)),
        );
        let err = decode_tiff_to_png(&splice_bomb, 1 << 20, 1 << 30, None).unwrap_err();
        assert!(is_over_budget(&err.0), "jpegtables splice bomb error: {}", err.0);
    }

    /// An OpenEXR decodes (both from disk and from a cloud).
    #[test]
    fn an_exr_decodes() {
        let pixels = |x: u32, y: u32| image::Rgb(match (x < 2, y == 0) {
            (true, true) => [1.0, 0.0, 0.0],
            (false, true) => [0.0, 1.0, 0.0],
            (true, false) => [0.0, 0.0, 1.0],
            (false, false) => [1.0, 1.0, 1.0],
        });
        let mut exr = std::io::Cursor::new(Vec::new());
        image::Rgb32FImage::from_fn(4, 2, pixels).write_to(&mut exr, image::ImageFormat::OpenExr).unwrap();
        let image = previewed("a.exr", exr.get_ref());
        assert_eq!(image.intrinsic_size(), Some([4.0, 2.0]));
        assert_eq!(colours(&image), FOUR_BY_TWO);

        // Over-budget OpenEXR (<= 8192 px a side, > 256 MiB float buffer) says too many pixels.
        assert!(is_over_budget("OpenEXR image exceeds pixel budget"));
        assert!(!is_over_budget("OpenEXR: truncated header"));
        let mut s = state_on(0, &["huge.exr"], "huge.exr");
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(open(&mut s, 0));
        handle_image_error(&mut s, false, true);
        let too_many: String = t!("preview.too_many_pixels").into();
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if *why == too_many));
    }

    /// An AVIF decodes (the file is Rune's, MIT: `tests/data/README.md`).
    #[test]
    fn an_avif_decodes() {
        let image = previewed("hello.avif", include_bytes!("../tests/data/hello-320.avif"));
        assert_eq!(image.intrinsic_size(), Some([320.0, 200.0]));
    }

    /// A JPEG XL decodes.
    #[test]
    fn a_jpeg_xl_decodes() {
        let image = previewed("a.jxl", include_bytes!("../tests/data/4x2.jxl"));
        assert_eq!(image.intrinsic_size(), Some([4.0, 2.0]));
        assert_eq!(colours(&image), FOUR_BY_TWO);
    }

    /// A JPEG XL on its side (orientation 6, in its header and again in its Exif) is turned
    /// upright once: a quarter turn clockwise, not a half turn.
    #[test]
    fn a_turned_jpeg_xl_is_turned_upright_once() {
        let image = previewed("turned.jxl", include_bytes!("../tests/data/4x2-orientation-6.jxl"));
        assert_eq!(image.intrinsic_size(), Some([2.0, 4.0]));
        assert_eq!(colours(&image), ["BR", "BR", "WG", "WG"]);
    }

    /// A phone-sized JPEG XL decodes: 4000×3000, one colour (so the file is small).
    #[test]
    fn a_12_mp_jpeg_xl_decodes() {
        let image = previewed("12mp.jxl", include_bytes!("../tests/data/4000x3000.jxl"));
        assert_eq!(image.intrinsic_size(), Some([4000.0, 3000.0]));
    }

    // In a window: presses and keys.

    type Rt = rune::Runtime<State>;

    /// The left pane on a folder of three SVG images and an archive, the keys in it, the
    /// decoder made as `setup` makes it.
    fn window() -> Rt {
        // One folder for every run, its files the same each time, so runs don't leave folders.
        let dir = std::env::temp_dir().join("openexplorer-preview-test");
        let _ = std::fs::create_dir_all(&dir);
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="300"><rect width="400" height="300" fill="#4a8"/></svg>"##;
        for name in ["a.svg", "b.svg", "c.svg"] {
            std::fs::write(dir.join(name), svg).unwrap();
        }
        // A text file had no preview when these tests were written: the archive stands in.
        let _ = std::fs::remove_file(dir.join("d.txt"));
        std::fs::write(dir.join("d.zip"), "d").unwrap();
        windowed(dir, "a.svg")
    }

    /// The left pane on folder `dir` here, `at` selected and the keys in it.
    fn windowed(dir: PathBuf, at: &str) -> Rt {
        windowed_at(dir, at, 1.0)
    }

    /// [`windowed`], in a window drawn at `scale` pixels a point.
    fn windowed_at(dir: PathBuf, at: &str, scale: f32) -> Rt {
        let mut s = init();
        s.panes[0] = Pane::new(Location::Local(dir));
        crate::load(&mut s, 0);
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, scale));
        frames(&mut rt);
        rt.update(|s, tx| {
            crate::click(s, 0, at, Mods::default());
            tx.focus(pane_key(0), false);
        });
        frames(&mut rt);
        rt
    }

    fn frames(rt: &mut Rt) {
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn hit(rt: &mut Rt, k: Key) {
        rt.key(KeyEvent { key: k, mods: Mods::default() });
        frames(rt);
    }

    /// Space, and the image decoded.
    fn opened(rt: &mut Rt) {
        hit(rt, space());
        rt.update(|s, _| {
            if let Some(Lightbox { shown: Shown::Image(image), .. }) = &s.preview {
                image.wait().expect("the image decodes");
            }
        });
        frames(rt);
        rt.update(|s, tx| {
            tick(s, 0.0, tx);
        });
        frames(rt);
    }

    fn is_open(rt: &mut Rt) -> bool {
        let mut open = false;
        rt.update(|s, _| open = s.preview.is_some());
        open
    }

    fn click_at(rt: &mut Rt, x: f32, y: f32) {
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        frames(rt);
    }

    /// Where `key` is laid out (not where a transition draws it now).
    fn rect(rt: &Rt, key: &str) -> [f32; 4] {
        rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key} shows")).target
    }

    /// A press on the header (not on Abrir) leaves the preview open; one on the backdrop closes it.
    #[test]
    fn a_press_on_the_header_stays_one_on_the_backdrop_closes() {
        let mut rt = window();
        opened(&mut rt);
        assert!(is_open(&mut rt));
        let r = rect(&rt, "image-preview-header");
        click_at(&mut rt, r[0] + 4.0, r[1] + r[3] / 2.0);
        assert!(is_open(&mut rt), "the header keeps it");
        let r = rect(&rt, "image-preview-count");
        click_at(&mut rt, r[0] + 3.0, r[1] + r[3] / 2.0);
        assert!(is_open(&mut rt), "the counter keeps it");
        click_at(&mut rt, 8.0, 6.0);
        assert!(!is_open(&mut rt), "the backdrop closes it");
    }

    /// The keys stay with the preview after a press on an arrow: Space closes it then.
    #[test]
    fn space_closes_after_pressing_next() {
        let mut rt = window();
        opened(&mut rt);
        let (x, y) = rt.find("image-preview-next").expect("the next arrow");
        click_at(&mut rt, x, y);
        let mut at = String::new();
        rt.update(|s, _| at = s.panes[0].cursor.clone().unwrap_or_default());
        assert_eq!(at, "b.svg");
        assert!(is_open(&mut rt));
        hit(&mut rt, space());
        assert!(!is_open(&mut rt));
    }

    /// Esc closes it and gives the keys back to the list: Down then moves the cursor.
    #[test]
    fn after_esc_the_list_has_the_keys() {
        let mut rt = window();
        opened(&mut rt);
        hit(&mut rt, Key::Escape);
        assert!(!is_open(&mut rt));
        hit(&mut rt, Key::Down);
        let mut at = String::new();
        rt.update(|s, _| at = s.panes[0].cursor.clone().unwrap_or_default());
        assert_eq!(at, "b.svg");
    }

    /// The counter's right edge sits 8 pt left of Rune's zoom bar, as wide as [`ZOOM_BAR_W`]
    /// says, and level with it; the counter reads "1 de 3".
    #[test]
    fn the_counter_sits_beside_the_zoom_bar() {
        let mut rt = window();
        opened(&mut rt);
        let bar = rect(&rt, "image-preview-controls");
        assert_eq!(bar[2], ZOOM_BAR_W, "Rune's zoom bar changed width");
        let count = rect(&rt, "image-preview-count");
        assert!((count[0] + count[2] - (bar[0] - 8.0)).abs() < 0.5, "{count:?} beside {bar:?}");
        assert!((count[1] + count[3] - (bar[1] + bar[3])).abs() < 0.5, "{count:?} level with {bar:?}");
        let words: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(words.iter().any(|w| w == "1 de 3"), "{words:?}");
    }

    // A text file in a window.

    /// A folder here of a 300-line Rust file, a short Markdown file and an image, the cursor on
    /// the Rust file.
    fn docs_window() -> Rt {
        let dir = std::env::temp_dir().join("openexplorer-preview-test-docs");
        let _ = std::fs::create_dir_all(&dir);
        let code: String = (1..=300).map(|n| format!("let line_{n} = {n};\n")).collect();
        std::fs::write(dir.join("long.rs"), code).unwrap();
        std::fs::write(dir.join("notes.md"), "# Notes\n\nA short note.\n").unwrap();
        std::fs::write(dir.join("a.svg"), r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="30"/>"##).unwrap();
        windowed(dir, "long.rs")
    }

    /// Runs the window until the text file shown is ready.
    fn doc_ready(rt: &mut Rt) {
        for _ in 0..500 {
            let mut ready = false;
            rt.update(|s, tx| {
                crate::poll(s, 0.0, tx);
                ready = doc(s).is_some();
            });
            frames(rt);
            if ready {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the text file never came");
    }

    /// Where row `key` of the text file is drawn, scrolled, if it's built.
    fn row_at(rt: &Rt, key: &str) -> Option<[f32; 4]> {
        rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key)).map(|e| e.rect)
    }

    fn scroll_of(rt: &mut Rt) -> String {
        let mut key = String::new();
        rt.update(|s, _| key = preview_text::scroll_key(s.preview.as_ref().unwrap().seq));
        key
    }

    fn settle(rt: &mut Rt) {
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }
    }

    /// Code shows full width on a sheet between the header and the zoom bar, which sits where
    /// Rune's does beside the counter. A press on the text keeps the preview; the wheel scrolls
    /// it over the sheet and beside it; Home and End go to its ends.
    #[test]
    fn a_text_file_shows_on_a_sheet_and_scrolls() {
        let mut rt = docs_window();
        hit(&mut rt, space());
        doc_ready(&mut rt);
        let sheet = rect(&rt, "preview-doc-sheet");
        assert_eq!(sheet, [44.0, 56.0, 1280.0 - 88.0, 800.0 - 112.0], "code full width");
        let bar = rect(&rt, "image-preview-controls");
        assert_eq!(bar[2], ZOOM_BAR_W);
        assert!((bar[0] + bar[2] / 2.0 - 640.0).abs() < 0.5 && (bar[1] + bar[3] - (800.0 - 12.0)).abs() < 0.5, "{bar:?} where Rune's is");
        let count = rect(&rt, "image-preview-count");
        assert!((count[0] + count[2] - (bar[0] - 8.0)).abs() < 0.5, "{count:?} beside {bar:?}");

        let first = row_at(&rt, "5:0").expect("the first row shows");
        click_at(&mut rt, sheet[0] + 300.0, first[1] + first[3] / 2.0);
        assert!(is_open(&mut rt), "a press on the text keeps it");

        rt.wheel(640.0, 400.0, -120.0);
        settle(&mut rt);
        let moved = row_at(&rt, "5:0").map(|r| r[1]);
        assert!(moved.is_none_or(|y| y < first[1] - 20.0), "the wheel over the sheet scrolls it: {moved:?} from {first:?}");
        let before = row_at(&rt, "5:20").map(|r| r[1]);
        rt.wheel(20.0, 200.0, -120.0);
        settle(&mut rt);
        assert_ne!(row_at(&rt, "5:20").map(|r| r[1]), before, "the wheel beside it scrolls it too");
        assert!(is_open(&mut rt));

        let scroll = scroll_of(&mut rt);
        hit(&mut rt, Key::End);
        settle(&mut rt);
        assert_eq!(rt.scroll_at_bottom(&scroll), Some(true), "End goes to the end");
        let last = row_at(&rt, "5:299").expect("the last row shows");
        assert!(last[1] + last[3] <= sheet[1] + sheet[3], "{last:?} inside {sheet:?}");
        hit(&mut rt, Key::Home);
        settle(&mut rt);
        assert_eq!(row_at(&rt, "5:0").map(|r| r[1]), Some(first[1]), "Home back to the top");
        hit(&mut rt, Key::Down);
        settle(&mut rt);
        assert!(row_at(&rt, "5:0").is_some_and(|r| r[1] < first[1]), "Down scrolls a little");
    }

    /// Ctrl and + (and + alone) make the text larger, not the window; 0 brings it back. At a
    /// larger size, End still shows the last line whole.
    #[test]
    fn the_zoom_keys_size_the_text() {
        let mut rt = docs_window();
        hit(&mut rt, space());
        doc_ready(&mut rt);
        let ctrl = Mods { ctrl: !cfg!(target_os = "macos"), cmd: cfg!(target_os = "macos"), ..Mods::default() };
        rt.key(KeyEvent { key: Key::Command('='), mods: ctrl });
        frames(&mut rt);
        let level = |rt: &mut Rt| {
            let mut l = 0;
            rt.update(|s, _| l = preview_text::LEVELS[s.preview.as_ref().unwrap().level]);
            l
        };
        assert_eq!(level(&mut rt), 110);
        for _ in 0..20 {
            hit(&mut rt, Key::Text("+".into()));
        }
        assert_eq!(level(&mut rt), 300);
        let words: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(words.iter().any(|w| w == "300%"), "{words:?}");
        let row = row_at(&rt, "12:0").expect("rows at 300%");
        assert_eq!(row[3], 60.0, "three times as tall");
        hit(&mut rt, Key::End);
        settle(&mut rt);
        let sheet = rect(&rt, "preview-doc-sheet");
        let last = row_at(&rt, "12:299").expect("the last row shows");
        assert!(last[1] + last[3] <= sheet[1] + sheet[3], "{last:?} inside {sheet:?}");
        hit(&mut rt, Key::Text("0".into()));
        assert_eq!(level(&mut rt), 100);
    }

    /// How long large text files take, for the record: on the reading thread (read, decode,
    /// rows, colours) and on the window's (the frame that first shows it, the slowest of the
    /// next ones, and End). Run in an optimised build, alone:
    /// `cargo test --release -p openexplorer -- --ignored preview::tests::text_preview_timings --nocapture`
    #[test]
    #[ignore]
    fn text_preview_timings() {
        use std::time::Instant;
        let dir = std::env::temp_dir().join("openexplorer-preview-timings");
        let _ = std::fs::create_dir_all(&dir);
        let section = "## Section\n\nA paragraph with *emphasis*, `code` and a [link](https://example.com), long enough to wrap once or twice at reading width in the preview.\n\n- one item\n- another item\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n";
        let table = format!(
            "| ID | Description | Status | Duration |\n| ---: | :--- | :--- | ---: |\n{}",
            (0..60_000).map(|n| format!("| {n} | Item row {n} with enough text to size | ok | {n} ms |\n")).collect::<String>()
        );
        let cases: [(&str, String); 6] = [
            ("big.rs", (0..100_000).map(|n| format!("    let v{n} = f({n}) + 1; // note\n")).collect()),
            ("min.json", "{\"a\":1},".repeat((preview_text::CAP / 8) as usize)),
            ("doc.md", section.repeat(preview_text::MARKDOWN_CAP / section.len())),
            ("table.md", table),
            ("long.md", section.repeat((3 << 20) / section.len())),
            // The most rows shown: a million empty lines (a 4 MB file of them has no preview).
            ("blank.txt", "\n".repeat(preview_text::MAX_ROWS)),
        ];
        for (name, body) in &cases {
            std::fs::write(dir.join(name), body).unwrap();
        }
        for round in 0..3 {
            for (name, body) in &cases {
                let mut rt = windowed(dir.clone(), name);
                let (form, lang) = (preview_text::form(&entry(name)).unwrap(), preview_text::language(&entry(name)));
                let started = Instant::now();
                let bytes = preview_text::read_file(&dir.join(name), &AtomicU64::new(0), 0).unwrap();
                let doc = preview_text::prepare(bytes, form, lang).unwrap();
                let thread = started.elapsed();
                let rows = doc.rows();
                rt.update(|s, _| {
                    // No read of its own: the one above is the one timed.
                    s.previews.images = None;
                    assert!(open(s, 0));
                    let seq = s.preview.as_ref().unwrap().seq;
                    arrived_doc(s, seq, Ok(doc));
                });
                let started = Instant::now();
                rt.frame(1.0 / 60.0);
                let first = started.elapsed();
                let mut next = std::time::Duration::ZERO;
                for _ in 0..10 {
                    let started = Instant::now();
                    rt.frame(1.0 / 60.0);
                    next = next.max(started.elapsed());
                }
                rt.key(KeyEvent { key: Key::End, mods: Mods::default() });
                let started = Instant::now();
                rt.frame(1.0 / 60.0);
                let end = started.elapsed();
                eprintln!(
                    "round {round} {name}: {} KB, {rows} rows; thread {:.1} ms; first frame {:.1} ms, next frames at most {:.1} ms, End {:.1} ms",
                    body.len() >> 10,
                    thread.as_secs_f64() * 1e3,
                    first.as_secs_f64() * 1e3,
                    next.as_secs_f64() * 1e3,
                    end.as_secs_f64() * 1e3
                );
            }
        }
    }

    /// A folder here named `name` holding `files` (name and contents), made afresh.
    fn folder(name: &str, files: &[(String, String)]) -> PathBuf {
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, body) in files {
            std::fs::write(dir.join(file), body).unwrap();
        }
        dir
    }

    fn rust_lines(n: usize) -> String {
        (1..=n).map(|n| format!("let line_{n} = {n};\n")).collect()
    }

    /// Where the text file's first row is drawn, at the size it shows at.
    fn first_row(rt: &mut Rt) -> Option<[f32; 4]> {
        let mut level = 0;
        rt.update(|s, _| level = s.preview.as_ref().unwrap().level);
        row_at(rt, &format!("{level}:0"))
    }

    /// The keys stay with a text file's preview after a press on its buttons (the next arrow,
    /// the width button, the zoom bar's +): Down scrolls it, then Space closes it.
    #[test]
    fn the_keys_stay_after_pressing_its_buttons() {
        let dir = folder("openexplorer-preview-test-buttons", &[("long.rs".into(), rust_lines(300)), ("more.rs".into(), rust_lines(300))]);
        for button in ["image-preview-next", "image-preview-width", "image-preview-zoom-in"] {
            let mut rt = windowed(dir.clone(), "long.rs");
            hit(&mut rt, space());
            doc_ready(&mut rt);
            let (x, y) = rt.find(button).unwrap_or_else(|| panic!("{button} shows"));
            click_at(&mut rt, x, y);
            doc_ready(&mut rt);
            settle(&mut rt);
            let top = first_row(&mut rt).unwrap_or_else(|| panic!("after {button}: no first row"));
            hit(&mut rt, Key::Down);
            settle(&mut rt);
            assert!(first_row(&mut rt).is_none_or(|r| r[1] < top[1]), "after {button}: Down scrolls");
            assert!(is_open(&mut rt));
            hit(&mut rt, space());
            assert!(!is_open(&mut rt), "after {button}: Space closes");
        }
    }

    /// The wheel over a text file's preview never reaches the list behind it: not over a short
    /// file with nothing to scroll, nor at a long one's end.
    #[test]
    fn the_wheel_stays_with_the_preview() {
        let mut files: Vec<(String, String)> = (0..300).map(|n| (format!("f{n:03}.bin"), String::new())).collect();
        files.push(("a_long.rs".into(), rust_lines(300)));
        files.push(("a_short.md".into(), "# Short\n\nNothing to scroll.\n".into()));
        let dir = folder("openexplorer-preview-test-wheel", &files);
        for name in ["a_short.md", "a_long.rs"] {
            let mut rt = windowed(dir.clone(), name);
            hit(&mut rt, space());
            doc_ready(&mut rt);
            if name == "a_long.rs" {
                hit(&mut rt, Key::End);
                settle(&mut rt);
            }
            let row = crate::row_key("f010.bin");
            let before = row_at(&rt, &row).expect("the list's row shows");
            // Over the list (the left pane's runs from 237 to 603 pt): under the sheet, beside a
            // narrow one, and under the header.
            for (x, y) in [(337.0, 388.0), (280.0, 388.0), (337.0, 30.0)] {
                rt.wheel(x, y, -360.0);
                settle(&mut rt);
            }
            assert_eq!(row_at(&rt, &row), Some(before), "{name}: the list stays");
            assert!(is_open(&mut rt));
            // Closed, the same wheel scrolls the list: the test can see it move.
            hit(&mut rt, Key::Escape);
            settle(&mut rt);
            rt.wheel(337.0, 388.0, -360.0);
            settle(&mut rt);
            assert_ne!(row_at(&rt, &row), Some(before), "{name}: closed, the list scrolls");
        }
    }

    /// Text wraps at reading width, and End still shows its last line whole.
    #[test]
    fn end_reaches_the_last_wrapped_line() {
        let long: String = (1..=200).map(|n| format!("{n} {}\n", "words that wrap at reading width ".repeat(10))).collect();
        let dir = folder("openexplorer-preview-test-wrap", &[("notes.txt".into(), long)]);
        let mut rt = windowed(dir, "notes.txt");
        hit(&mut rt, space());
        doc_ready(&mut rt);
        let sheet = rect(&rt, "preview-doc-sheet");
        assert_eq!(sheet[2], 640.0, "reading width");
        let first = row_at(&rt, "5:0").expect("the first row");
        assert!(first[3] >= 60.0, "wrapped over lines: {first:?}");
        let scroll = scroll_of(&mut rt);
        hit(&mut rt, Key::End);
        for _ in 0..4 {
            settle(&mut rt);
        }
        assert_eq!(rt.scroll_at_bottom(&scroll), Some(true));
        let last = row_at(&rt, "5:199").expect("the last row shows");
        assert!(last[1] >= sheet[1] && last[1] + last[3] <= sheet[1] + sheet[3] + 0.5, "{last:?} inside {sheet:?}");
    }

    /// Markdown opens at reading width; the header's button widens it, and its words say what
    /// it does next.
    /// A click on a Markdown file's link (including URLs inside inline code) opens it only when
    /// it's a web page's: one to an email address, a file or another file beside it opens nothing
    /// (the test window records what would open instead of opening it).
    #[test]
    fn only_a_web_link_opens() {
        let links = [
            ("web", "[web](https://example.com/notes)", "https://example.com/notes"),
            ("mail", "[mail](mailto:someone@example.com)", ""),
            ("program", "[program](file:///C:/Windows/System32/calc.exe)", ""),
            ("beside", "[beside](other.md)", ""),
            ("https://example.com/inline", "`https://example.com/inline`", "https://example.com/inline"),
            ("http://example.com/plain", "`http://example.com/plain`", "http://example.com/plain"),
            ("mailto:inline@example.com", "`mailto:inline@example.com`", ""),
            ("file:///C:/Windows/System32/notepad.exe", "`file:///C:/Windows/System32/notepad.exe`", ""),
        ];
        let md: String = links.iter().map(|(_, line, _)| format!("{line}\n\n")).collect();
        let dir = folder("openexplorer-preview-test-links", &[("links.md".to_string(), md)]);
        let mut rt = windowed(dir, "links.md");
        hit(&mut rt, space());
        doc_ready(&mut rt);
        let mut opened = Vec::new();
        for (needle, _, _) in links {
            let at = rt
                .elements()
                .into_iter()
                .find(|e| !e.exiting && e.text.as_deref().is_some_and(|t| t.trim_matches(|c| matches!(c, '\u{202f}' | '\u{2066}' | '\u{2069}' | '\u{200b}')) == needle))
                .unwrap_or_else(|| panic!("the {needle} link shows"))
                .rect;
            click_at(&mut rt, at[0] + 12.0, at[1] + at[3] / 2.0);
            opened.extend(rt.take_url_requests().into_iter().map(|url| (needle, url)));
        }
        assert_eq!(
            opened,
            [
                ("web", "https://example.com/notes".to_string()),
                ("https://example.com/inline", "https://example.com/inline".to_string()),
                ("http://example.com/plain", "http://example.com/plain".to_string()),
            ]
        );
        assert!(is_open(&mut rt));
    }

    /// A single large Markdown table past [`preview_text::MARKDOWN_CAP`] formats row by row,
    /// virtualises distant rows, scrolls vertically, reaches the last row on `End`, widens on
    /// `toggle_width`, and scrolls horizontally when wider than the sheet.
    #[test]
    fn large_markdown_table_virtualizes_scrolls_widens_and_scrolls_wide() {
        use std::fmt::Write;
        const ROWS: usize = 1_500;
        let mut table = String::from(
            "| ID | EndpointPrincipalSemQuebraMuitoLongo | Responsavel | ObservacaoTecnicaSemQuebraMuitoLongaParaEstourarLargura | DetalheAdicionalSemQuebraMuitoLongoParaPassarLarguraTotal |\n| ---: | :--- | :--- | :--- | :--- |\n",
        );
        for i in 0..ROWS {
            writeln!(
                table,
                "| {i} | https://servico-{i:04}.exemplo.com/api/v2/operacoes/sincronizacao/lote | Equipe-{i} | IdentificadorUnicoExtensoParaManterLarguraNaturalDaColuna-{i:04} | BlocoComplementarDeLarguraFixaSemEspacosParaGarantirOverflow-{i:04} |"
            )
            .unwrap();
        }
        assert!(table.len() > preview_text::MARKDOWN_CAP);

        let dir = folder("openexplorer-preview-test-big-table", &[("table.md".to_string(), table)]);
        let mut rt = windowed(dir, "table.md");
        hit(&mut rt, space());
        doc_ready(&mut rt);
        settle(&mut rt);
        rt.update(|s, tx| {
            crate::poll(s, 0.0, tx);
        });
        frames(&mut rt);

        rt.update(|s, _| assert!(doc(s).is_some_and(|d| d.formatted())));
        let sheet = rect(&rt, "preview-doc-sheet");
        assert_eq!(sheet[2], 640.0, "opens at reading width");

        let mounted_rows = rt.elements().into_iter().filter(|e| !e.exiting && e.role == "row").count();
        assert!((2..ROWS).contains(&mounted_rows), "virtualised rows: {mounted_rows}");
        assert!(row_at(&rt, "r0").is_some(), "first body row mounted");
        assert!(row_at(&rt, "r1499").is_none(), "last body row not mounted yet");

        let first = row_at(&rt, "r0").unwrap();
        assert!(first[2] > sheet[2], "wide table overflows reading width ({} > {})", first[2], sheet[2]);
        assert!(row_at(&rt, "h-gutter").is_some(), "horizontal scrollbar gutter shows for wide table");

        // Horizontal scroll shifts the wide row left.
        let scroll = scroll_of(&mut rt);
        let x_before = first[0];
        rt.update(|_, tx| tx.scroll_to_x(&scroll, 240.0));
        settle(&mut rt);
        let x_after = row_at(&rt, "r0").unwrap()[0];
        assert!(x_after < x_before - 100.0, "horizontal scroll moved row left: {x_before} -> {x_after}");

        // Vertical scroll and Key::End reach the bottom row, Key::Home returns to top.
        rt.wheel(640.0, 400.0, -120.0);
        settle(&mut rt);
        let moved_y = row_at(&rt, "r0").map(|r| r[1]);
        assert!(moved_y.is_none_or(|y| y < first[1] - 20.0), "wheel scrolls table: {moved_y:?} from {first:?}");

        hit(&mut rt, Key::End);
        for _ in 0..4 {
            settle(&mut rt);
        }
        assert_eq!(rt.scroll_at_bottom(&scroll), Some(true), "End reaches bottom");
        let last = row_at(&rt, "r1499").expect("last row mounted at End");
        assert!(last[1] >= sheet[1] && last[1] + last[3] <= sheet[1] + sheet[3] + 0.5, "{last:?} inside {sheet:?}");

        hit(&mut rt, Key::Home);
        for _ in 0..4 {
            settle(&mut rt);
        }
        assert!(row_at(&rt, "r0").is_some(), "Home returns to top");

        // Width toggle widens sheet to full width and keeps wide table scrolling horizontally.
        let (wx, wy) = rt.find("image-preview-width").expect("the width button");
        click_at(&mut rt, wx, wy);
        settle(&mut rt);
        rt.update(|s, tx| {
            crate::poll(s, 0.0, tx);
        });
        frames(&mut rt);
        let wide_sheet = rect(&rt, "preview-doc-sheet");
        assert_eq!(wide_sheet[2], 1280.0 - 88.0, "full width");
        let wide_row = row_at(&rt, "r0").expect("first row mounted at full width");
        assert!(wide_row[2] > wide_sheet[2], "wide table still overflows full width");
        assert!(row_at(&rt, "h-gutter").is_some(), "horizontal scrollbar gutter stays for wide table");
        assert!(is_open(&mut rt));
    }

    /// A wide Mermaid flowchart fits inside the reading-width sheet without overflowing its card.
    #[test]
    fn mermaid_diagram_fits_inside_sheet() {
        let md = "```mermaid\nflowchart LR\n    AlphaService[Alpha Service Node] --> BetaGateway[Beta Gateway Node] --> GammaWorker[Gamma Worker Node] --> DeltaStore[Delta Store Node]\n```\n";
        let dir = folder("openexplorer-preview-test-mermaid", &[("flow.md".to_string(), md.to_string())]);
        let mut rt = windowed(dir, "flow.md");
        hit(&mut rt, space());
        doc_ready(&mut rt);
        settle(&mut rt);
        let sheet = rect(&rt, "preview-doc-sheet");
        assert_eq!(sheet[2], 640.0, "reading width");
        let figure = rt.elements().into_iter().find(|e| !e.exiting && e.role == "figure").expect("Mermaid figure");
        let diagram = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some("diagram"))
            .expect("Mermaid diagram drawing");
        assert!(
            diagram.rect[0] >= figure.rect[0] + 15.5 && diagram.rect[0] + diagram.rect[2] <= figure.rect[0] + figure.rect[2] - 15.5,
            "Mermaid diagram {:?} fits inside padded card {:?}",
            diagram.rect,
            figure.rect
        );
    }

    #[test]
    fn the_width_button_widens_markdown() {
        let mut rt = docs_window();
        hit(&mut rt, space());
        doc_ready(&mut rt);
        hit(&mut rt, Key::Right);
        doc_ready(&mut rt);
        let mut at = String::new();
        rt.update(|s, _| at = s.panes[0].cursor.clone().unwrap_or_default());
        assert_eq!(at, "notes.md");
        assert_eq!(rect(&rt, "preview-doc-sheet")[2], 640.0, "reading width");
        let labels = |rt: &Rt| rt.elements().into_iter().filter(|e| e.key.as_deref() == Some("image-preview-width")).filter_map(|e| e.label).collect::<Vec<_>>();
        assert_eq!(labels(&rt), ["Largura total"]);
        let (x, y) = rt.find("image-preview-width").expect("the width button");
        click_at(&mut rt, x, y);
        assert_eq!(rect(&rt, "preview-doc-sheet")[2], 1280.0 - 88.0, "full width");
        assert_eq!(labels(&rt), ["Largura de leitura"]);
        assert!(is_open(&mut rt));
    }

    // PDFs.

    /// The test PDF: three pages (A4, US Letter, A4 turned), each with a black shape.
    const THREE_PAGES: &[u8] = include_bytes!("../tests/data/3-pages.pdf");

    /// Space opens the preview on a PDF, not on a Google document named as one.
    #[test]
    fn space_opens_on_a_pdf() {
        let mut s = state_on(0, &["a.pdf", "Fotos", "b.zip"], "a.pdf");
        assert!(press(&mut s, 0, space()));
        assert_eq!(s.preview.as_ref().map(|lb| lb.items.len()), Some(1));
        let google = Entry { mime: Some("application/vnd.google-apps.form".into()), ..entry("Form.pdf") };
        assert!(!previewable(&google));
    }

    /// Runs `poll` until the PDF shown opened, or has no preview.
    fn pump_pdf(s: &mut State) {
        for _ in 0..3000 {
            crate::poll(s, 0.0, &mut Tx::default());
            match &s.preview.as_ref().unwrap().shown {
                Shown::Failed(_) => return,
                Shown::Pdf(doc) if doc.opened() => return,
                _ => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
        panic!("the PDF never came");
    }

    /// A folder here of the test PDF, the same cut short, one that needs a password and one
    /// over the cap (only its size: it's never read).
    fn pdf_folder() -> PathBuf {
        let locked = include_bytes!("../tests/data/3-pages-password.pdf").to_vec();
        let files = [("a.pdf", THREE_PAGES.to_vec()), ("damaged.pdf", THREE_PAGES[..300].to_vec()), ("locked.pdf", locked)];
        let dir = std::env::temp_dir().join("openexplorer-preview-test-pdf");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (name, bytes) in files {
            std::fs::write(dir.join(name), bytes).unwrap();
        }
        let big = std::fs::File::create(dir.join("big.pdf")).unwrap();
        big.set_len(CAP + 1).unwrap();
        dir
    }

    /// A PDF here is read and opened on threads, never sent to Windows' thumbnail: three
    /// pages, and the pages in view and one past them drawn once the window says which are in
    /// view. A capture waits for them.
    #[test]
    fn a_pdf_here_opens_and_draws_its_pages_in_view() {
        let mut s = opened_here(pdf_folder(), "a.pdf");
        assert!(!settled(&s), "a capture waits for the read");
        pump_pdf(&mut s);
        let lb = s.preview.as_ref().unwrap();
        assert!(!lb.asked_shell);
        let Shown::Pdf(doc) = &lb.shown else { panic!("a.pdf isn't shown") };
        assert_eq!(doc.pages(), 3);
        assert!(!settled(&s), "no page is drawn before the window lays them out");
        let seq = lb.seq;
        pdf_visible(&mut s, seq, 0..1);
        for _ in 0..3000 {
            crate::poll(&mut s, 0.0, &mut Tx::default());
            if settled(&s) && pdf(&s).unwrap().drawn(1).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(settled(&s), "page 1 never drawn");
        let doc = pdf(&s).unwrap();
        // As it opens, the widest page (the A4 turned, 842 points) shows 720 points wide; so the
        // A4 upright shows 595/842 of that, at 100% scale.
        let (w, h) = doc.drawn(0).unwrap();
        assert!((507..=509).contains(&w) && (718..=720).contains(&h), "{w}×{h}");
        assert!(doc.drawn(1).is_some(), "the page after the view, drawn ahead");
        assert!(doc.drawn(2).is_none(), "not the one after it");
    }

    /// A damaged PDF says it couldn't be read; one that needs a password says so; one over the
    /// cap that it's too large, without reading it.
    #[test]
    fn a_pdf_without_a_preview_says_why() {
        let dir = pdf_folder();
        for (name, why) in [("damaged.pdf", t!("preview.couldnt_read_this_pdf")), ("locked.pdf", t!("preview.this_pdf_needs_a_password"))] {
            let mut s = opened_here(dir.clone(), name);
            pump_pdf(&mut s);
            assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(w) if w == why), "{name}");
        }
        let s = opened_here(dir, "big.pdf");
        let lb = s.preview.as_ref().unwrap();
        assert!(matches!(&lb.shown, Shown::Failed(why) if *why == too_large(CAP)), "said at once");
        assert!(!lb.reading && !lb.asked_shell);
    }

    /// What comes for a PDF left behind is dropped: its bytes, and its thread's pages.
    #[test]
    fn a_pdf_left_behind_is_dropped() {
        let mut s = state_on(0, &["a.pdf", "b.pdf"], "a.pdf");
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(open(&mut s, 0));
        let old = s.preview.as_ref().unwrap().seq;
        step(&mut s, 1);
        let seq = s.preview.as_ref().unwrap().seq;
        arrived(&mut s, old, Ok(THREE_PAGES.to_vec()));
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Loading), "a.pdf's bytes, late, show nothing");
        arrived(&mut s, seq, Ok(THREE_PAGES.to_vec()));
        pump_pdf(&mut s);
        assert_eq!(pdf(&s).map(preview_pdf::Doc::pages), Some(3));
        // A page of the PDF left behind, however late, changes nothing.
        let page = preview_pdf::Got::Page { page: 0, scale: 1.0, w: 1, h: 1, rgba: Arc::from(vec![0u8; 4]) };
        arrived_pdf(&mut s, old, page);
        assert_eq!(pdf(&s).unwrap().drawn(0), None);
        arrived_pdf(&mut s, old, preview_pdf::Got::Opened(Err("old".into())));
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Pdf(_)));
    }

    /// The left pane on a folder of the 12-page manual and the test PDF, the manual in the
    /// preview, opened and its pages in view drawn.
    fn pdf_window(name: &str) -> Rt {
        let dir = folder(&format!("openexplorer-preview-test-pdf-{name}"), &[]);
        std::fs::write(dir.join("a.pdf"), THREE_PAGES).unwrap();
        std::fs::write(dir.join("manual.pdf"), include_bytes!("../tests/data/manual.pdf")).unwrap();
        let mut rt = windowed(dir, "manual.pdf");
        hit(&mut rt, space());
        pdf_settled(&mut rt);
        rt
    }

    /// Runs the window until the PDF shown has its pages in view drawn.
    fn pdf_settled(rt: &mut Rt) {
        for _ in 0..1000 {
            let mut done = false;
            rt.update(|s, tx| {
                crate::poll(s, 0.0, tx);
                done = settled(s) && pdf(s).is_some_and(preview_pdf::Doc::opened);
            });
            frames(rt);
            if done {
                settle(rt);
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the PDF's pages never came");
    }

    /// Key `k`, then `poll` as the app runs it after a handler (the test window has none).
    fn hit_polled(rt: &mut Rt, k: Key) {
        hit(rt, k);
        rt.update(|s, tx| {
            crate::poll(s, 0.0, tx);
        });
        frames(rt);
    }

    fn pdf_of(rt: &mut Rt, f: impl FnOnce(&preview_pdf::Doc, Zoom) -> String) -> String {
        let mut out = String::new();
        rt.update(|s, _| out = f(pdf(s).unwrap(), s.preview.as_ref().unwrap().pdf_zoom));
        out
    }

    /// An A4 manual opens at 91%, its pages 720 points wide, centred under the header, its
    /// scroll bar 4 points right of them; the chips read "2 de 2" and "Página 1 de 12", and the
    /// zoom bar "91%".
    #[test]
    fn a_pdf_shows_its_pages_centred_at_91_percent() {
        let mut rt = pdf_window("centred");
        let page = rect(&rt, "pdf-page-0");
        assert_eq!(page[..3], [280.0, 56.0, 720.0]);
        let words: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(words.iter().any(|w| w == "91%"), "{words:?}");
        assert!(words.iter().any(|w| w == "2 de 2"), "{words:?}");
        assert_eq!(pdf_of(&mut rt, |d, _| d.page_said()), "Página 1 de 12");
        let bar = rect(&rt, "preview-pdf-page");
        let count = rect(&rt, "image-preview-count");
        let zoom = rect(&rt, "image-preview-controls");
        assert!((count[0] + count[2] + 8.0 - bar[0]).abs() < 0.5 && (bar[0] + bar[2] + 8.0 - zoom[0]).abs() < 0.5, "{count:?} {bar:?} {zoom:?}");
        let area = rect(&rt, "preview-pdf");
        assert!((area[0] + area[2] - (280.0 + 720.0 + 4.0 + crate::scrollbars::GUTTER)).abs() < 0.5, "the bar right of the pages: {area:?}");
    }

    /// Page Down and End scroll the pages and the chip follows; + zooms a step from 91% to 100%
    /// and keeps the same page in view; 0 is 100% too; the header's button fits the pages to
    /// the width, and − afterwards takes it back off.
    #[test]
    fn a_pdf_scrolls_and_zooms() {
        let mut rt = pdf_window("zooms");
        for _ in 0..4 {
            hit(&mut rt, Key::PageDown);
            settle(&mut rt);
        }
        let at = pdf_of(&mut rt, |d, _| d.at().to_string());
        assert_ne!(at, "0", "Page Down moved on");
        assert_eq!(pdf_of(&mut rt, |d, _| d.page_said()), format!("Página {} de 12", at.parse::<usize>().unwrap() + 1));
        hit_polled(&mut rt, Key::Text("+".into()));
        pdf_settled(&mut rt);
        assert_eq!(pdf_of(&mut rt, |d, z| format!("{z:?} {}", d.percent(z).round())), "Percent(100) 100");
        assert_eq!(pdf_of(&mut rt, |d, _| d.at().to_string()), at, "the same page in view");
        assert_eq!(rect(&rt, &format!("pdf-page-{at}"))[2].round(), 793.0, "595 PDF points at 100%: 793 points wide");
        hit_polled(&mut rt, Key::Text("-".into()));
        hit_polled(&mut rt, Key::Text("-".into()));
        assert_eq!(pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round())), "80");
        hit_polled(&mut rt, Key::Text("0".into()));
        assert_eq!(pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round())), "100");

        let (x, y) = rt.find("image-preview-width").expect("the width button");
        click_at(&mut rt, x, y);
        rt.update(|s, tx| {
            crate::poll(s, 0.0, tx);
        });
        pdf_settled(&mut rt);
        assert_eq!(pdf_of(&mut rt, |_, z| format!("{z:?}")), "Width");
        assert_eq!(pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round())), "148");
        assert!(is_open(&mut rt));
        hit_polled(&mut rt, Key::Text("-".into()));
        assert_eq!(pdf_of(&mut rt, |_, z| format!("{z:?}")), "Percent(125)", "− takes it off the width");

        hit(&mut rt, Key::End);
        pdf_settled(&mut rt);
        assert_eq!(pdf_of(&mut rt, |d, _| d.page_said()), "Página 12 de 12");
        hit(&mut rt, Key::Home);
        pdf_settled(&mut rt);
        assert_eq!(pdf_of(&mut rt, |d, _| d.page_said()), "Página 1 de 12");
        // Left and Right still step through the files.
        hit(&mut rt, Key::Left);
        let mut at = String::new();
        rt.update(|s, _| at = s.panes[0].cursor.clone().unwrap_or_default());
        assert_eq!(at, "a.pdf");
    }

    /// A press on a page or on the scroll bar's strip keeps the preview open; the wheel over a
    /// page scrolls the pages, never the list behind; a press beside the pages closes it.
    #[test]
    fn a_pdf_keeps_presses_and_the_wheel() {
        let mut rt = pdf_window("presses");
        let page = rect(&rt, "pdf-page-0");
        click_at(&mut rt, page[0] + page[2] / 2.0, page[1] + 300.0);
        assert!(is_open(&mut rt), "a press on a page keeps it");
        let area = rect(&rt, "preview-pdf");
        click_at(&mut rt, area[0] + area[2] - 8.0, area[1] + area[3] / 2.0);
        assert!(is_open(&mut rt), "a press on the bar's strip keeps it");
        click_at(&mut rt, page[0] + page[2] + 6.0, page[1] + 300.0);
        assert!(is_open(&mut rt), "a press between the page and its bar keeps it");
        let row = crate::row_key("a.pdf");
        let before = row_at(&rt, &row);
        for _ in 0..6 {
            rt.wheel(640.0, 400.0, -360.0);
            settle(&mut rt);
        }
        assert_ne!(pdf_of(&mut rt, |d, _| d.page_said()), "Página 1 de 12", "the wheel scrolls the pages");
        assert_eq!(row_at(&rt, &row), before, "the list stays");
        click_at(&mut rt, 120.0, 400.0);
        assert!(!is_open(&mut rt), "a press beside the pages closes it");
    }

    /// This process's memory in MB, working set and private, as Windows counts it (none elsewhere).
    fn memory_mb() -> (f64, f64) {
        let ask = format!("$p = Get-Process -Id {}; \"$($p.WorkingSet64) $($p.PrivateMemorySize64)\"", std::process::id());
        let out = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &ask]).output().ok();
        let words = out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        let mut n = words.split(' ').map(|w| w.parse::<f64>().unwrap_or(0.0) / 1_048_576.0);
        (n.next().unwrap_or(0.0), n.next().unwrap_or(0.0))
    }

    /// How a long PDF does, for the record: the time to open it and to show its first pages,
    /// what a Page Down costs the window's thread and how long its new pages take to come, and
    /// the memory before and after paging through it all. Run in an optimised build, alone, the
    /// PDF's path in `OPENEXPLORER_PDF`:
    /// `cargo test --release -p openexplorer -- --ignored preview::tests::pdf_preview_timings --nocapture`
    #[test]
    #[ignore]
    fn pdf_preview_timings() {
        use std::time::{Duration, Instant};
        let Ok(path) = std::env::var("OPENEXPLORER_PDF") else { panic!("OPENEXPLORER_PDF names no PDF") };
        let path = PathBuf::from(path);
        let dir = folder("openexplorer-preview-pdf-timings", &[]);
        std::fs::copy(&path, dir.join("long.pdf")).unwrap();
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        for round in 0..3 {
            let mut rt = windowed(dir.clone(), "long.pdf");
            let before = memory_mb();
            let started = Instant::now();
            rt.key(KeyEvent { key: space(), mods: Mods::default() });
            let (mut opened, mut shown) = (None, None);
            while shown.is_none() && started.elapsed() < Duration::from_secs(60) {
                let (mut open, mut done) = (false, false);
                rt.update(|s, tx| {
                    crate::poll(s, 0.0, tx);
                    open = pdf(s).is_some_and(preview_pdf::Doc::opened);
                    done = open && settled(s);
                });
                rt.frame(1.0 / 60.0);
                if open && opened.is_none() {
                    opened = Some(started.elapsed());
                }
                if done {
                    shown = Some(started.elapsed());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let (opened, shown) = (opened.expect("opened"), shown.expect("first pages shown"));
            let pages = pdf_of(&mut rt, |d, _| d.pages().to_string());
            let last = format!("Página {pages} de {pages}");
            // Page Down to the end: the frame each one takes, and the time until its pages are
            // drawn and ready.
            let (mut frames, mut waits, mut steps, mut along) = (Vec::new(), Vec::new(), 0, Vec::new());
            while pdf_of(&mut rt, |d, _| d.page_said()) != last && steps < 2000 {
                rt.key(KeyEvent { key: Key::PageDown, mods: Mods::default() });
                let at = Instant::now();
                rt.frame(1.0 / 60.0);
                frames.push(ms(at.elapsed()));
                loop {
                    let mut done = false;
                    rt.update(|s, tx| {
                        crate::poll(s, 0.0, tx);
                        done = settled(s);
                    });
                    rt.frame(1.0 / 60.0);
                    if done || at.elapsed() > Duration::from_secs(10) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                waits.push(ms(at.elapsed()));
                steps += 1;
                if steps % 100 == 0 {
                    along.push(format!("{steps}: {:.0}", memory_mb().1));
                }
            }
            let after = memory_mb();
            let stats = |v: &mut Vec<f64>| {
                v.sort_by(f64::total_cmp);
                (v[v.len() / 2], v[v.len() * 95 / 100], v[v.len() - 1])
            };
            let (f50, f95, fmax) = stats(&mut frames);
            let (w50, w95, wmax) = stats(&mut waits);
            eprintln!(
                "round {round}: {pages} pages; opened {:.0} ms, first pages shown {:.0} ms; {steps} Page Downs: frame p50 {f50:.1} p95 {f95:.1} max {fmax:.1} ms, pages ready p50 {w50:.0} p95 {w95:.0} max {wmax:.0} ms; memory before {:.0}/{:.0} MB (working set/private), after {:.0}/{:.0} MB; private MB along the way {along:?}",
                ms(opened),
                ms(shown),
                before.0,
                before.1,
                after.0,
                after.1
            );
        }
    }

    /// The memory of the worst case, for the record: a long PDF at the top zoom (300%) on a
    /// screen at 200%, paged through 20 Page Downs. Private memory after opening, after
    /// zooming, at the most along the way and at the end. Run in an optimised build, alone, the
    /// PDF's path in `OPENEXPLORER_PDF`:
    /// `cargo test --release -p openexplorer -- --ignored --exact preview::tests::pdf_top_zoom_memory --nocapture`
    #[test]
    #[ignore]
    fn pdf_top_zoom_memory() {
        use std::time::{Duration, Instant};
        let Ok(path) = std::env::var("OPENEXPLORER_PDF") else { panic!("OPENEXPLORER_PDF names no PDF") };
        let dir = folder("openexplorer-preview-pdf-memory", &[]);
        std::fs::copy(PathBuf::from(path), dir.join("long.pdf")).unwrap();
        let wait = |rt: &mut Rt| {
            let at = Instant::now();
            loop {
                let mut done = false;
                rt.update(|s, tx| {
                    crate::poll(s, 0.0, tx);
                    done = settled(s) && pdf(s).is_some_and(preview_pdf::Doc::opened);
                });
                rt.frame(1.0 / 60.0);
                if done || at.elapsed() > Duration::from_secs(30) {
                    return at.elapsed();
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let mut rt = windowed_at(dir, "long.pdf", 2.0);
        let before = memory_mb().1;
        hit(&mut rt, space());
        wait(&mut rt);
        let opened = memory_mb().1;
        for _ in 0..12 {
            hit_polled(&mut rt, Key::Text("+".into()));
        }
        let zoom = wait(&mut rt);
        let zoomed = memory_mb().1;
        let percent = pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round()));
        let drawn = pdf_of(&mut rt, |d, _| format!("{:?}", d.drawn(0)));
        let (mut most, mut slowest) = (zoomed, Duration::ZERO);
        for _ in 0..20 {
            hit(&mut rt, Key::PageDown);
            slowest = slowest.max(wait(&mut rt));
            most = most.max(memory_mb().1);
        }
        let end = memory_mb().1;
        eprintln!("{percent}% at scale 2, page 1 drawn {drawn} (in {:.0} ms); private MB: before {before:.0}, opened {opened:.0}, zoomed {zoomed:.0}, most over 20 Page Downs {most:.0}, end {end:.0}; slowest Page Down until drawn {:.0} ms", zoom.as_secs_f64() * 1e3, slowest.as_secs_f64() * 1e3);
    }

    /// Zoomed wider than the window, the pages scroll sideways too, and no page is drawn over
    /// Rune's 8192 pixels a side.
    #[test]
    fn a_pdf_zoomed_past_the_window_scrolls_sideways() {
        let mut rt = pdf_window("sideways");
        for _ in 0..12 {
            hit_polled(&mut rt, Key::Text("+".into()));
        }
        pdf_settled(&mut rt);
        assert_eq!(pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round())), "300");
        let area = rect(&rt, "preview-pdf");
        assert!(area[0] >= 44.0 - 8.0 && area[0] + area[2] <= 1280.0 - 44.0 + 0.5, "{area:?}");
        let page = rect(&rt, "pdf-page-0");
        assert!(page[2] > area[2], "wider than the view: {page:?}");
        // The pages' view starts at the arrows' room, and its bars sit 4 points off it, right
        // and below.
        let mut seq = 0;
        rt.update(|s, _| seq = s.preview.as_ref().unwrap().seq);
        let view = rect(&rt, &preview_pdf::scroll_key(seq));
        let gutter = crate::scrollbars::GUTTER;
        assert_eq!(view, [44.0, 56.0, 1280.0 - 88.0 - 4.0 - gutter, 800.0 - 112.0 - 4.0 - gutter]);
        assert_eq!(area, [44.0, 56.0, 1280.0 - 88.0, 800.0 - 112.0]);
        // A4 at 300%: 2381 × 3368 points, as many pixels.
        let drawn = pdf_of(&mut rt, |d, _| format!("{:?}", d.drawn(0)));
        assert!(["Some((2380, 3368))", "Some((2381, 3368))"].contains(&drawn.as_str()), "{drawn}");
    }

    /// The preview on the 40-page PDF whose first page is A4 turned and the rest A4 upright,
    /// opened and its pages in view drawn.
    fn mixed_window(name: &str) -> Rt {
        let dir = folder(&format!("openexplorer-preview-test-pdf-{name}"), &[]);
        std::fs::write(dir.join("mixed.pdf"), include_bytes!("../tests/data/mixed-sizes.pdf")).unwrap();
        let mut rt = windowed(dir, "mixed.pdf");
        hit(&mut rt, space());
        pdf_settled(&mut rt);
        rt
    }

    /// The pages showing in the PDF's view as the window laid them out: each page and how many
    /// points of it show, from the top down.
    fn pages_in_view(rt: &mut Rt) -> Vec<(usize, f32)> {
        let mut seq = 0;
        rt.update(|s, _| seq = s.preview.as_ref().unwrap().seq);
        let view = rect(rt, &preview_pdf::scroll_key(seq));
        // The pages' rects are in the view's content, before its scroll.
        let y = preview_pdf::scrolled(seq);
        let mut shown: Vec<(usize, f32)> = rt
            .elements()
            .into_iter()
            .filter(|e| !e.exiting)
            .filter_map(|e| {
                let i = e.key.as_deref()?.strip_prefix("pdf-page-")?.parse().ok()?;
                let r = [e.target[0], e.target[1] - y, e.target[2], e.target[3]];
                let shown = (r[1] + r[3]).min(view[1] + view[3]) - r[1].max(view[1]);
                (shown > 0.5).then_some((i, shown))
            })
            .collect();
        shown.sort_by_key(|&(i, _)| i);
        shown
    }

    /// The page most of the view shows, from 1, as the window laid them out.
    fn most_shown(rt: &mut Rt) -> usize {
        let shown = pages_in_view(rt);
        let most = shown.iter().fold((0, 0.0), |best, &(i, h)| if h > best.1 + 0.5 { (i, h) } else { best });
        most.0 + 1
    }

    /// The page at the view's top, from 1, and how far down it the view starts (0 to 1).
    fn page_at_top(rt: &mut Rt) -> (usize, f32) {
        let mut seq = 0;
        rt.update(|s, _| seq = s.preview.as_ref().unwrap().seq);
        let top = rect(rt, &preview_pdf::scroll_key(seq))[1];
        let i = pages_in_view(rt)[0].0;
        let page = rect(rt, &format!("pdf-page-{i}"));
        (i + 1, (top + preview_pdf::scrolled(seq) - page[1]).max(0.0) / page[3])
    }

    /// Pages of mixed sizes: after End, the chip names the page the view shows most of, not one
    /// a guess at the pages' heights would put there.
    #[test]
    fn a_pdf_of_mixed_pages_names_the_page_in_view_at_its_end() {
        let mut rt = mixed_window("mixed-end");
        hit(&mut rt, Key::End);
        pdf_settled(&mut rt);
        let shown = pages_in_view(&mut rt);
        assert!(shown.iter().any(|&(i, _)| i == 39), "the last page shows: {shown:?}");
        let most = most_shown(&mut rt);
        assert_eq!(pdf_of(&mut rt, |d, _| d.page_said()), format!("Página {most} de 40"), "{shown:?}");
    }

    /// A page in view not drawn yet shows a spinner amid the part of it the view can show; drawn,
    /// it shows none.
    #[test]
    fn a_page_not_drawn_yet_shows_a_spinner() {
        let mut rt = mixed_window("mixed-spinner");
        let spinners = |rt: &Rt| rt.elements().into_iter().filter(|e| !e.exiting && e.role == "progressbar" && e.path.contains("pdf-page-39")).map(|e| e.target).collect::<Vec<_>>();
        assert!(spinners(&rt).is_empty(), "the last page isn't laid out yet");
        // End, and the window not told yet that the page came.
        hit(&mut rt, Key::End);
        let spinner = spinners(&rt);
        assert_eq!(spinner.len(), 1, "{spinner:?}");
        let page = rect(&rt, "pdf-page-39");
        let tall = page[3].min(800.0 - 112.0);
        assert!((spinner[0][1] + spinner[0][3] / 2.0 - (page[1] + tall / 2.0)).abs() < 1.0, "amid the part in view: {spinner:?} {page:?}");
        pdf_settled(&mut rt);
        assert!(spinners(&rt).is_empty(), "drawn");
    }

    /// Pages of mixed sizes: from the start, with only the first pages laid out, the pages' list
    /// is as tall as all of them, so the scroll bar's thumb is already its right size.
    #[test]
    fn a_pdf_of_mixed_pages_is_as_tall_as_its_pages_from_the_start() {
        let mut rt = mixed_window("mixed-height");
        let total: f32 = pdf_of(&mut rt, |d, z| d.total_height(z).to_string()).parse().unwrap();
        let shown = pages_in_view(&mut rt);
        assert!(shown.iter().all(|&(i, _)| i < 10), "only the first pages are laid out: {shown:?}");
        let list = rect(&rt, "preview-pdf-pages");
        assert!((list[3] - total).abs() < 1.0, "the list is {} tall, the pages {total}", list[3]);
    }

    /// Fitted to the width, a window made narrower keeps the same page at the top of the view,
    /// though every page grows shorter, near the same place on it: Rune keeps the scroll's share
    /// of the way down, within 5 % of a page here (without it, the next page came up).
    #[test]
    fn a_pdf_keeps_its_place_when_the_window_narrows() {
        let mut rt = pdf_window("narrows");
        let (x, y) = rt.find("image-preview-width").expect("the width button");
        click_at(&mut rt, x, y);
        rt.update(|s, tx| {
            crate::poll(s, 0.0, tx);
        });
        pdf_settled(&mut rt);
        for _ in 0..9 {
            hit(&mut rt, Key::PageDown);
        }
        settle(&mut rt);
        pdf_settled(&mut rt);
        let (page, into) = page_at_top(&mut rt);
        assert!(page > 3 && into > 0.05, "Page Down went down into a page: page {page} {into:.3}");
        let wide = rect(&rt, &format!("pdf-page-{}", page - 1))[2];
        rt.set_viewport((1000.0, 800.0), 1.0);
        frames(&mut rt);
        pdf_settled(&mut rt);
        assert!(rect(&rt, &format!("pdf-page-{}", page - 1))[2] < wide - 100.0, "the pages narrowed with the window");
        let (now, now_into) = page_at_top(&mut rt);
        assert!(now == page && (now_into - into).abs() < 0.05, "page {page} {into:.3} at the top before, page {now} {now_into:.3} after");
    }

    /// At a set zoom, a window made shorter leaves the pages where they were: the place at the
    /// top of the view doesn't move.
    #[test]
    fn a_pdf_at_a_set_zoom_stays_put_when_the_window_shortens() {
        let mut rt = pdf_window("shortens");
        for _ in 0..9 {
            hit(&mut rt, Key::PageDown);
        }
        settle(&mut rt);
        pdf_settled(&mut rt);
        let (page, into) = page_at_top(&mut rt);
        assert!(page > 3, "Page Down went down: page {page}");
        rt.set_viewport((1280.0, 640.0), 1.0);
        frames(&mut rt);
        pdf_settled(&mut rt);
        assert_eq!(pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round())), "91");
        let (now, now_into) = page_at_top(&mut rt);
        assert!(now == page && (now_into - into).abs() < 0.005, "page {page} {into:.3} at the top before, page {now} {now_into:.3} after");
    }

    /// Pages of mixed sizes: + keeps the page at the top of the view there, the same way down
    /// it, and the chip names the page the view shows most of.
    #[test]
    fn a_pdf_of_mixed_pages_keeps_its_place_through_a_zoom() {
        let mut rt = mixed_window("mixed-zoom");
        for _ in 0..30 {
            hit(&mut rt, Key::PageDown);
        }
        settle(&mut rt);
        pdf_settled(&mut rt);
        let (page, into) = page_at_top(&mut rt);
        assert!(page > 20, "Page Down went far down: page {page}");
        hit_polled(&mut rt, Key::Text("+".into()));
        pdf_settled(&mut rt);
        assert_eq!(pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round())), "67", "a step up from 64%, where the turned page is 720 points wide");
        let (now, now_into) = page_at_top(&mut rt);
        assert!(now == page && (now_into - into).abs() < 0.02, "page {page} {into:.3} at the top before, page {now} {now_into:.3} after: {:?}", pages_in_view(&mut rt));
        let most = most_shown(&mut rt);
        assert_eq!(pdf_of(&mut rt, |d, _| d.page_said()), format!("Página {most} de 40"));
    }

    // Video and audio. Nothing here waits for a player to open: a plain test run draws no
    // frame, and a headless audio clip opens its file the first time its state is read.

    /// A folder here named `name` of the test clip (`a.mp4`), a second of tone (`b.wav`), a
    /// picture and a text file, made afresh.
    fn media_folder(name: &str) -> PathBuf {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="30"/>"##;
        let dir = folder(name, &[("c.svg".into(), svg.into()), ("d.txt".into(), "notes\n".into())]);
        std::fs::write(dir.join("a.mp4"), include_bytes!("../tests/data/clip.mp4")).unwrap();
        std::fs::write(dir.join("b.wav"), crate::tone_wav(1)).unwrap();
        dir
    }

    /// A state whose left pane lists folder `dir` here, the cursor on `name`, with the decoder
    /// and the waker `setup` gives.
    fn set_up_here(dir: PathBuf, name: &str) -> State {
        let mut s = init();
        s.panes[0] = Pane::new(Location::Local(dir));
        crate::load(&mut s, 0);
        s.panes[0].cursor = Some(name.into());
        s.panes[0].selected = [name.to_string()].into();
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        s.waker = Some(Arc::new(|| {}));
        s
    }

    /// The video or audio file the preview shows: whether it's audio, or `None` when it shows
    /// something else.
    fn media(s: &State) -> Option<bool> {
        player(s).map(Player::is_audio)
    }

    /// Space opens the preview on a video and on an audio file here, playing each from its path,
    /// nothing read on a thread nor asked of Windows; the arrows reach the picture and the text
    /// file too.
    #[test]
    fn space_opens_on_a_video_and_an_audio_file() {
        let dir = media_folder("openexplorer-preview-test-media");
        for (name, audio) in [("a.mp4", false), ("b.wav", true)] {
            let mut s = set_up_here(dir.clone(), name);
            assert!(press(&mut s, 0, space()), "Space opens on {name}");
            assert_eq!(media(&s), Some(audio), "{name}");
            let lb = s.preview.as_ref().unwrap();
            assert_eq!(lb.items.len(), 4);
            assert!(!lb.reading && !lb.asked_shell && !lb.images, "{name}");
            assert!(player(&s).unwrap().is_playing(), "{name} plays as it opens");
            assert!(!player(&s).unwrap().muted(), "{name} plays with sound");
        }
        // Opened before `setup` (a scene): it waits for the waker, and `setup` plays it.
        let mut s = set_up_here(dir, "a.mp4");
        s.waker = None;
        assert!(open(&mut s, 0));
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Loading));
        s.waker = Some(Arc::new(|| {}));
        start(&mut s);
        assert_eq!(media(&s), Some(false));
    }

    /// The steps go through images, videos, audio files, text files and PDFs alike, in the pane's
    /// order; the arrows then say file, not image. Each video or audio file plays in turn, and
    /// the one left behind stops.
    #[test]
    fn steps_pass_through_videos_and_audio_files() {
        let mut s = state_on(0, &["a.png", "b.mp4", "c.zip", "d.mp3", "e.txt", "f.pdf"], "a.png");
        assert!(open(&mut s, 0));
        assert!(!s.preview.as_ref().unwrap().images);
        let mut at = Vec::new();
        for _ in 0..5 {
            step(&mut s, 1);
            at.push(cursor(&s).to_string());
        }
        assert_eq!(at, ["b.mp4", "d.mp3", "e.txt", "f.pdf", "a.png"]);

        let mut s = set_up_here(media_folder("openexplorer-preview-test-media-steps"), "a.mp4");
        assert!(open(&mut s, 0));
        let video = player(&s).unwrap().clone();
        step(&mut s, 1);
        assert_eq!((cursor(&s), media(&s)), ("b.wav", Some(true)));
        assert!(!video.is_playing(), "the video left behind stopped");
        let audio = player(&s).unwrap().clone();
        step(&mut s, 1);
        assert_eq!(cursor(&s), "c.svg");
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Image(_)));
        assert!(!audio.is_playing(), "the audio file left behind stopped");
        step(&mut s, 1);
        assert_eq!(cursor(&s), "d.txt");
        assert!(s.preview.as_ref().unwrap().reading, "the text file is read");
        step(&mut s, 1);
        assert_eq!((cursor(&s), media(&s)), ("a.mp4", Some(false)));
        step(&mut s, -1);
        assert_eq!(cursor(&s), "d.txt", "and back");
    }

    /// With a video playing, the keys keep their meaning: Space closes the preview, Enter opens
    /// the file in its program (the simulated drive says it can't), Right steps to the next file;
    /// each stops the video.
    #[test]
    fn the_keys_keep_their_meaning_over_a_video() {
        let clip = media_folder("openexplorer-preview-test-media-keys").join("a.mp4");
        for k in [space(), Key::Enter, Key::Right] {
            let mut s = state_on(0, &["a.mp4", "b.wav"], "a.mp4");
            assert!(open(&mut s, 0));
            let video = Player::file(&clip);
            video.play();
            s.preview.as_mut().unwrap().shown = Shown::Media(video.clone());
            assert!(waiting_key(&mut s, &KeyEvent { key: k.clone(), mods: Mods::default() }, &mut Tx::default()), "{k:?}");
            assert!(!video.is_playing(), "{k:?} stops the video");
            match k {
                Key::Right => assert_eq!((cursor(&s), s.preview.is_some()), ("b.wav", true)),
                Key::Enter => {
                    assert!(s.preview.is_none());
                    assert_eq!(s.status, t!("actions.the_simulated_drive_is_only"), "Enter asked to open it");
                }
                _ => assert!(s.preview.is_none() && s.status.is_empty(), "Space closes it, and only that"),
            }
        }
    }

    /// The window hiding in the tray or the app ending: the preview goes, and what it played stops
    /// though the last frame drawn may still hold the video.
    #[test]
    fn ending_the_preview_stops_what_plays() {
        let clip = media_folder("openexplorer-preview-test-media-end").join("a.mp4");
        let mut s = state_on(0, &["a.mp4", "b.wav"], "a.mp4");
        assert!(open(&mut s, 0));
        let video = Player::file(&clip);
        video.play();
        s.preview.as_mut().unwrap().shown = Shown::Media(video.clone());
        let before = s.previews.latest.load(Ordering::Relaxed);
        end(&mut s);
        assert!(s.preview.is_none());
        assert!(!video.is_playing(), "the video stops");
        assert!(s.previews.latest.load(Ordering::Relaxed) > before, "a read on its way stops");
    }

    /// A video or audio file in a cloud over the cap says it's too large, nothing read; one here
    /// as large plays from its path.
    #[test]
    fn a_cloud_video_over_the_cap_isnt_read() {
        let mut s = state_on(0, &["big.mp4"], "big.mp4");
        s.panes[0].set_entries(Ok(vec![Entry { size: Some(CAP + 1), ..entry("big.mp4") }, Entry { size: Some(CAP + 1), ..entry("big.wav") }]));
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        s.waker = Some(Arc::new(|| {}));
        assert!(open(&mut s, 0));
        for name in ["big.mp4", "big.wav"] {
            let lb = s.preview.as_ref().unwrap();
            assert_eq!(cursor(&s), name);
            assert!(matches!(&lb.shown, Shown::Failed(why) if *why == too_large(CAP)), "{name}");
            assert!(!lb.reading, "{name}");
            step(&mut s, 1);
        }

        let dir = media_folder("openexplorer-preview-test-media-big");
        std::fs::File::create(dir.join("big.mp4")).unwrap().set_len(CAP + 1).unwrap();
        let mut s = set_up_here(dir, "big.mp4");
        assert!(open(&mut s, 0));
        assert_eq!(media(&s), Some(false), "here, it plays");
    }

    /// The bytes read of a video or an audio file elsewhere play from memory, the video's as a
    /// video and the audio file's as audio; what comes for a file left behind is dropped, and a
    /// read that failed says why.
    #[test]
    fn bytes_from_a_cloud_play_from_memory() {
        let clip: Arc<[u8]> = Arc::from(&include_bytes!("../tests/data/clip.mp4")[..]);
        let tone: Arc<[u8]> = Arc::from(crate::tone_wav(1));
        let mut s = state_on(0, &["a.mp4", "b.wav"], "a.mp4");
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        s.waker = Some(Arc::new(|| {}));
        assert!(open(&mut s, 0));
        let video = s.preview.as_ref().unwrap().seq;
        arrived_media(&mut s, video, Ok(clip.clone()));
        assert_eq!(media(&s), Some(false));
        assert!(player(&s).unwrap().is_playing() && !player(&s).unwrap().muted());
        step(&mut s, 1);
        let audio = s.preview.as_ref().unwrap().seq;
        arrived_media(&mut s, video, Ok(clip));
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Loading), "a.mp4's bytes, late, show nothing");
        arrived_media(&mut s, audio, Ok(tone));
        assert_eq!(media(&s), Some(true));
        start(&mut s);
        let again = s.preview.as_ref().unwrap().seq;
        arrived_media(&mut s, again, Err("the server said no".into()));
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if why == "the server said no"));
    }

    /// A video or audio format this system's player doesn't open says so, nothing read or played:
    /// Flash video everywhere but Linux; on macOS, WebM, Windows Media and Ogg too.
    #[test]
    fn a_format_the_player_doesnt_open_says_so() {
        let names = ["a.flv", "a.webm", "a.wma", "a.ogg"];
        let rejected: Vec<&str> = names.into_iter().filter(|n| !plays(&entry(n))).collect();
        let expected: &[&str] = if cfg!(target_os = "macos") {
            &names
        } else if cfg!(windows) {
            &["a.flv"]
        } else {
            &[]
        };
        assert_eq!(rejected, expected);
        assert!(plays(&entry("a.mp4")) && plays(&entry("a.mp3")) && !plays(&entry("a.png")) && !plays(&entry("a.zip")));
        let dir = media_folder("openexplorer-preview-test-media-formats");
        for name in rejected {
            std::fs::write(dir.join(name), "not played").unwrap();
            let mut s = set_up_here(dir.clone(), name);
            assert!(press(&mut s, 0, space()), "Space opens on {name}");
            let lb = s.preview.as_ref().unwrap();
            assert!(matches!(&lb.shown, Shown::Failed(why) if why == t!("preview.no_preview_for_this_format")), "{name}");
            assert!(!lb.reading && !lb.asked_shell, "{name}");
        }
    }

    /// A press on the video plays or pauses it and keeps the preview, and the keys stay with it:
    /// Space then closes it.
    #[test]
    fn a_press_on_the_video_keeps_the_keys() {
        let mut rt = windowed(media_folder("openexplorer-preview-test-media-press"), "a.mp4");
        rt.update(|s, _| s.waker = Some(Arc::new(|| {})));
        hit(&mut rt, space());
        let state = |rt: &mut Rt| {
            let mut out = (false, false);
            rt.update(|s, _| out = player(s).map(|p| (p.is_playing(), matches!(p.state(), PlayerState::Failed(_)))).expect("the video shows"));
            out
        };
        let (before, _) = state(&mut rt);
        let (x, y) = rt.find("preview-media-video").expect("the video shows");
        click_at(&mut rt, x, y);
        assert!(is_open(&mut rt), "a press on the video keeps it");
        let (after, failed) = state(&mut rt);
        // Elsewhere the test machine may lack the system's player (GStreamer in WSL): the clip
        // then can't open, and play or pause changes nothing.
        assert!(before != after || (failed && !cfg!(windows)), "the press plays or pauses it (failed: {failed})");
        hit(&mut rt, space());
        assert!(!is_open(&mut rt), "Space closes it");
    }

    #[test]
    fn media_time_formats_cleanly() {
        assert_eq!(format_media_time(0.0), "0:00");
        assert_eq!(format_media_time(2.9), "0:02");
        assert_eq!(format_media_time(65.0), "1:05");
        assert_eq!(format_media_time(3661.0), "1:01:01");
        assert_eq!(format_media_time(-5.0), "0:00");
        assert_eq!(format_media_time(f64::NAN), "0:00");
    }

    /// Volume and mute act on the player right away and carry across arrow steps.
    #[test]
    fn volume_and_mute_controls_and_carry_across_steps() {
        let dir = media_folder("openexplorer-preview-test-volume");
        let mut s = set_up_here(dir, "a.mp4");
        assert!(press(&mut s, 0, space()));
        let p = player(&s).unwrap();
        assert!((p.volume() - 1.0).abs() < 1e-4 && !p.muted());

        set_volume(&mut s, 0.35);
        assert!((player(&s).unwrap().volume() - 0.35).abs() < 1e-4);
        assert!(!player(&s).unwrap().muted());

        toggle_mute(&mut s);
        assert!(player(&s).unwrap().muted());

        toggle_mute(&mut s);
        assert!(!player(&s).unwrap().muted());
        assert!((player(&s).unwrap().volume() - 0.35).abs() < 1e-4);

        set_volume(&mut s, 0.0);
        assert!(player(&s).unwrap().muted(), "sliding to 0 mutes");

        toggle_mute(&mut s);
        assert!(!player(&s).unwrap().muted() && player(&s).unwrap().volume() > 0.0, "unmuting from 0 restores sound");

        set_volume(&mut s, 0.6);
        step(&mut s, 1);
        assert_eq!(cursor(&s), "b.wav");
        let audio = player(&s).unwrap();
        assert!((audio.volume() - 0.6).abs() < 1e-4 && !audio.muted(), "volume carries to next file");
    }

    /// An audio file opens on its clean card with the bottom bar (play, seek, mute, volume, close),
    /// and its mute and close buttons work without dismissing unexpectedly.
    #[test]
    fn media_bar_and_audio_card_controls_work() {
        let mut rt = windowed(media_folder("openexplorer-preview-test-audio-bar"), "b.wav");
        rt.update(|s, _| s.waker = Some(Arc::new(|| {})));
        hit(&mut rt, space());
        frames(&mut rt);
        for key in ["preview-media-audio", "preview-media-play", "preview-media-seek", "preview-media-mute", "preview-media-volume", rune_kit::image_zoom::CLOSE_KEY] {
            assert!(rt.find(key).is_some(), "missing media bar / card element {key}");
        }
        let (mx, my) = rt.find("preview-media-mute").unwrap();
        click_at(&mut rt, mx, my);
        assert!(is_open(&mut rt));
        let mut muted = false;
        rt.update(|s, _| muted = player(s).unwrap().muted());
        assert!(muted, "mute button mutes the player");
        click_at(&mut rt, mx, my);
        rt.update(|s, _| muted = player(s).unwrap().muted());
        assert!(!muted, "mute button unmutes the player");

        let (cx, cy) = rt.find(rune_kit::image_zoom::CLOSE_KEY).unwrap();
        click_at(&mut rt, cx, cy);
        assert!(!is_open(&mut rt), "close button closes preview");
    }

    #[test]
    fn remote_media_stream_coalesces_short_probes_seeks_and_handles_eof() {
        let data: Vec<u8> = (0..1500u32).map(|i| (i * 29 % 251) as u8).collect();
        let fetched = Arc::new(Mutex::new(Vec::<(u64, u64)>::new()));
        let (data_srv, fetched_srv) = (data.clone(), fetched.clone());
        let latest = Arc::new(AtomicU64::new(7));
        let stream = RemoteMediaStream::new(
            MediaRangeSource::Custom(Arc::new(move |start, end, keep_going| {
                assert!(keep_going());
                fetched_srv.lock().unwrap().push((start, end));
                Ok(data_srv[start as usize..end as usize].to_vec())
            })),
            data.len() as u64,
            "mp4".into(),
            latest,
            7,
            512,
            4,
        );

        // Multiple short probes inside block 0 trigger only 1 fetch.
        let mut buf = [0u8; 8];
        assert_eq!(stream.read_at(0, &mut buf).unwrap(), 8);
        assert_eq!(&buf, &data[0..8]);
        assert_eq!(stream.read_at(16, &mut buf).unwrap(), 8);
        assert_eq!(&buf, &data[16..24]);
        assert_eq!(stream.read_at(400, &mut buf).unwrap(), 8);
        assert_eq!(&buf, &data[400..408]);
        assert_eq!(fetched.lock().unwrap().as_slice(), &[(0, 512)]);

        // Out-of-order seek to tail block (clamped to len) and back to block 0 (still cached).
        let mut tail = [0u8; 64];
        assert_eq!(stream.read_at(1480, &mut tail).unwrap(), 20);
        assert_eq!(&tail[..20], &data[1480..1500]);
        assert_eq!(stream.read_at(100, &mut buf).unwrap(), 8);
        assert_eq!(&buf, &data[100..108]);
        assert_eq!(fetched.lock().unwrap().as_slice(), &[(0, 512), (1024, 1500)]);

        // Cross-block read spanning block 0 and block 1.
        let mut span = [0u8; 32];
        assert_eq!(stream.read_at(500, &mut span).unwrap(), 32);
        assert_eq!(&span, &data[500..532]);
        assert_eq!(fetched.lock().unwrap().as_slice(), &[(0, 512), (1024, 1500), (512, 1024)]);

        // EOF and beyond-EOF return 0; empty dst returns 0.
        assert_eq!(stream.read_at(1500, &mut buf).unwrap(), 0);
        assert_eq!(stream.read_at(99_999, &mut buf).unwrap(), 0);
        assert_eq!(stream.read_at(0, &mut []).unwrap(), 0);
    }

    #[test]
    fn remote_media_stream_evicts_lru_bounded_cache() {
        let data: Vec<u8> = (0..512u32).map(|i| i as u8).collect();
        let fetches = Arc::new(Mutex::new(Vec::<u64>::new()));
        let (data_srv, fetches_srv) = (data.clone(), fetches.clone());
        let stream = RemoteMediaStream::new(
            MediaRangeSource::Custom(Arc::new(move |start, end, _| {
                fetches_srv.lock().unwrap().push(start);
                Ok(data_srv[start as usize..end as usize].to_vec())
            })),
            data.len() as u64,
            "mp4".into(),
            Arc::new(AtomicU64::new(1)),
            1,
            64,
            2,
        );

        let mut b = [0u8; 4];
        // Fill cache with blocks 0 and 1.
        stream.read_at(0, &mut b).unwrap();
        stream.read_at(64, &mut b).unwrap();
        // Touch block 0 again so block 1 becomes least recently used.
        stream.read_at(8, &mut b).unwrap();
        // Read block 2 -> evicts block 1, keeps block 0 and block 2.
        stream.read_at(128, &mut b).unwrap();
        assert_eq!(stream.cache.lock().unwrap().entries.len(), 2);
        // Block 0 is still cached (no new fetch), block 1 must be fetched again.
        let before = fetches.lock().unwrap().len();
        stream.read_at(12, &mut b).unwrap();
        assert_eq!(fetches.lock().unwrap().len(), before);
        stream.read_at(68, &mut b).unwrap();
        assert_eq!(fetches.lock().unwrap().len(), before + 1);
    }

    #[test]
    fn remote_media_stream_cancels_immediately_when_latest_changes() {
        let latest = Arc::new(AtomicU64::new(10));
        let calls = Arc::new(AtomicU64::new(0));
        let calls_srv = calls.clone();
        let latest_srv = latest.clone();
        let stream = RemoteMediaStream::new(
            MediaRangeSource::Custom(Arc::new(move |_, _, keep_going| {
                calls_srv.fetch_add(1, Ordering::Relaxed);
                latest_srv.store(11, Ordering::Relaxed);
                if !keep_going() {
                    return Err(openexplorer_remote::CANCELLED.into());
                }
                Ok(vec![1; 64])
            })),
            1024,
            "mp4".into(),
            latest.clone(),
            10,
            64,
            4,
        );

        // Cancelled during fetch -> Interrupted, nothing cached.
        let mut buf = [0u8; 16];
        let err = stream.read_at(0, &mut buf).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(stream.cache.lock().unwrap().entries.is_empty());

        // Subsequent read_at while latest != seq fails immediately without calling source.
        let err = stream.read_at(0, &mut buf).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn provider_routing_over_and_under_cap() {
        use openexplorer_remote::{Protocol, Server};
        let server = |protocol: Protocol| Server {
            id: "s".into(),
            name: "s".into(),
            protocol,
            brand: None,
            host: "h".into(),
            port: protocol.default_port(),
            user: String::new(),
            root: "/".into(),
            key: None,
            host_key: None,
            cert: None,
            connections: 4,
            implicit: false,
            base_id: String::new(),
            base_path: Vec::new(),
            base: None,
        };
        let sized = |name: &str, size: Option<u64>| Entry { size, ..entry(name) };
        let over = sized("movie.mp4", Some(CAP + 1));
        let under = sized("clip.mp4", Some(CAP));
        let no_size = sized("stream.mp4", None);

        assert_eq!(media_plan(&over, &Location::Local(PathBuf::from("C:\\v"))), MediaPlan::Local);
        assert_eq!(media_plan(&over, &Location::Mock(Vec::new())), MediaPlan::TooLarge);
        assert_eq!(media_plan(&under, &Location::Mock(Vec::new())), MediaPlan::Buffered);

        // Google Drive: binary files > CAP stream; <= CAP or None buffer; Google Docs > CAP refuse.
        let drive = Location::drive("ana@gmail.com", crate::model::Space::MyDrive);
        assert_eq!(media_plan(&over, &drive), MediaPlan::Stream(CAP + 1));
        assert_eq!(media_plan(&under, &drive), MediaPlan::Buffered);
        assert_eq!(media_plan(&no_size, &drive), MediaPlan::Buffered);
        let gdoc = Entry { mime: Some("application/vnd.google-apps.document".into()), ..over.clone() };
        assert_eq!(media_plan(&gdoc, &drive), MediaPlan::TooLarge);

        // Streaming servers/clouds: > CAP stream; <= CAP or None buffer.
        for p in [Protocol::Sftp, Protocol::Dav, Protocol::Davs, Protocol::Mega, Protocol::Dropbox, Protocol::B2, Protocol::OneDrive] {
            let loc = Location::Server { server: Box::new(server(p)), path: Vec::new(), find: None };
            assert_eq!(media_plan(&over, &loc), MediaPlan::Stream(CAP + 1), "{p:?}");
            assert_eq!(media_plan(&under, &loc), MediaPlan::Buffered, "{p:?}");
            assert_eq!(media_plan(&no_size, &loc), MediaPlan::Buffered, "{p:?}");
        }

        // Non-streaming servers/wrappers: keep CAP = 64 MB limit.
        for p in [Protocol::Crypt, Protocol::Ftp, Protocol::Ftps, Protocol::Telegram, Protocol::Seafile] {
            let loc = Location::Server { server: Box::new(server(p)), path: Vec::new(), find: None };
            assert_eq!(media_plan(&over, &loc), MediaPlan::TooLarge, "{p:?}");
            assert_eq!(media_plan(&under, &loc), MediaPlan::Buffered, "{p:?}");
        }
    }

    #[test]
    fn player_stream_smoke_over_clip_mp4_and_debug_redacts_secrets() {
        let clip = include_bytes!("../tests/data/clip.mp4");
        let stream_impl = Arc::new(RemoteMediaStream::new(
            MediaRangeSource::Custom(Arc::new(move |start, end, _| Ok(clip[start as usize..end as usize].to_vec()))),
            clip.len() as u64,
            "mp4".into(),
            Arc::new(AtomicU64::new(1)),
            1,
            4096,
            8,
        ));
        let dbg = format!("{stream_impl:?}");
        assert!(dbg.contains("RemoteMediaStream") && !dbg.contains("Bearer") && !dbg.contains("Basic"), "{dbg}");
        let ms = MediaStream::new(stream_impl);
        assert_eq!((ms.len(), ms.mime(), ms.ext()), (clip.len() as u64, "video/mp4", "mp4"));
        let player = Player::stream(ms);
        player.play();
        assert!(!player.is_audio());
        player.pause();
    }

    #[test]
    fn stale_webp_export_or_copy_does_not_surface_error_or_copy_after_close_or_step() {
        let valid_webp = crate::preview_webp::encode_rgba_to_webp(2, 2, &[255u8; 16]).unwrap();

        // 1. Preview closed (`s.preview = None`): stale errors and stale copy payload are ignored.
        let mut rt = rune::Runtime::new(init(), ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        rt.update(|s, tx| {
            assert!(s.preview.is_none());
            webp_saved(s, 1, PathBuf::from("closed.webp"), Err("cancelled".into()));
            assert!(s.status.is_empty(), "stale save error must not set status after close: {}", s.status);
            assert!(s.status_alert.is_empty(), "stale save error must not set status_alert after close: {}", s.status_alert);

            webp_ready_for_copy(s, 1, Err("cancelled".into()), tx);
            assert!(s.status.is_empty(), "stale copy error must not set status after close: {}", s.status);
            assert!(s.status_alert.is_empty(), "stale copy error must not set status_alert after close: {}", s.status_alert);

            webp_ready_for_copy(s, 1, Ok((valid_webp.clone(), None)), tx);
        });
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| {
            assert!(
                s.status.is_empty(),
                "stale copy payload must not emit clipboard copy after close: {}",
                s.status
            );
        });

        // 2. Preview stepped to another file (`lb.seq != stale_seq`): stale errors and copy are ignored.
        let mut s = state_on(0, &["a.pdf", "b.txt"], "a.pdf");
        open(&mut s, 0);
        let first_seq = s.preview.as_ref().unwrap().seq;
        step(&mut s, 1);
        let second_seq = s.preview.as_ref().unwrap().seq;
        assert_ne!(first_seq, second_seq);
        s.status.clear();
        s.status_alert.clear();

        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        rt.update(|s, tx| {
            webp_saved(s, first_seq, PathBuf::from("stepped.webp"), Err("cancelled".into()));
            assert!(s.status.is_empty(), "stale save error must not set status after step: {}", s.status);
            assert!(s.status_alert.is_empty(), "stale save error must not set status_alert after step: {}", s.status_alert);

            webp_ready_for_copy(s, first_seq, Err("cancelled".into()), tx);
            assert!(s.status.is_empty(), "stale copy error must not set status after step: {}", s.status);
            assert!(s.status_alert.is_empty(), "stale copy error must not set status_alert after step: {}", s.status_alert);

            webp_ready_for_copy(s, first_seq, Ok((valid_webp, None)), tx);
        });
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| {
            assert!(
                s.status.is_empty(),
                "stale copy payload must not emit clipboard copy after step: {}",
                s.status
            );
        });
    }

    #[test]
    fn preview_transform_rotation_fill_fit_and_zoom_bar_width() {
        assert_eq!(ZOOM_BAR_W, 157.0);

        let dir = std::env::temp_dir().join(format!("openexplorer-preview-rot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 8x4 non-square PNG so rotation swaps intrinsic dimensions [8, 4] <-> [4, 8].
        let mut img_bytes = Vec::new();
        image::RgbaImage::from_fn(8, 4, |x, y| {
            if x < 4 && y < 2 {
                image::Rgba([255, 0, 0, 255])
            } else {
                image::Rgba([0, 128, 255, 255])
            }
        })
        .write_to(&mut std::io::Cursor::new(&mut img_bytes), image::ImageFormat::Png)
        .unwrap();
        std::fs::write(dir.join("rect.png"), &img_bytes).unwrap();
        std::fs::write(dir.join("other.png"), &img_bytes).unwrap();

        let mut rt = windowed(dir.clone(), "rect.png");
        hit(&mut rt, space());
        for _ in 0..200 {
            let mut ready = false;
            rt.update(|s, tx| {
                crate::poll(s, 0.0, tx);
                ready = settled(s)
                    && matches!(
                        s.preview.as_ref().map(|lb| &lb.shown),
                        Some(Shown::Image(img)) if img.is_ready() && img.error().is_none()
                    );
            });
            frames(&mut rt);
            if ready {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        // Verify zoom bar stays 157pt and transform pill sits 8pt to its right.
        let bar = rect(&rt, "image-preview-controls");
        assert_eq!(bar[2], ZOOM_BAR_W);
        let tf_bar = rect(&rt, "image-preview-transform-bar");
        assert!((tf_bar[0] - (bar[0] + bar[2] + 8.0)).abs() < 1.0, "transform bar {tf_bar:?} beside {bar:?}");

        // Rotate CW (0 -> 1) via UI button click swaps intrinsic size [8, 4] -> [4, 8].
        let _cw = rect(&rt, "image-preview-rotate-cw");
        rt.click("image-preview-rotate-cw");
        frames(&mut rt);
        rt.update(|s, _| {
            let lb = s.preview.as_ref().unwrap();
            assert_eq!(lb.transform.quarter_turns, 1);
            let Shown::Image(base) = &lb.shown else { panic!("expected image") };
            assert_eq!(active_image(lb, base).intrinsic_size(), Some([4.0, 8.0]));
        });

        // Rotate CCW (1 -> 0) via UI button click restores [8, 4].
        let _ccw = rect(&rt, "image-preview-rotate-ccw");
        rt.click("image-preview-rotate-ccw");
        frames(&mut rt);
        rt.update(|s, _| {
            let lb = s.preview.as_ref().unwrap();
            assert_eq!(lb.transform.quarter_turns, 0);
            let Shown::Image(base) = &lb.shown else { panic!("expected image") };
            assert_eq!(active_image(lb, base).intrinsic_size(), Some([8.0, 4.0]));
        });

        // Keyboard `r` / `Shift+R` rotate CW and CCW cleanly.
        rt.key(KeyEvent { key: Key::Text("r".into()), mods: Mods::default() });
        frames(&mut rt);
        assert_eq!(rt.state.preview.as_ref().unwrap().transform.quarter_turns, 1);
        rt.key(KeyEvent {
            key: Key::Text("R".into()),
            mods: Mods { shift: true, ..Mods::default() },
        });
        frames(&mut rt);
        assert_eq!(rt.state.preview.as_ref().unwrap().transform.quarter_turns, 0);

        // Fill -> manual zoom-out (`0` / fit) clears fill_mode in tick -> single Fill click re-fills!
        rt.update(|s, _| {
            s.settings.animations = false;
            s.preview_zoom.set_reduced_motion(true);
        });
        let _fill_btn = rect(&rt, "image-preview-fill-fit");
        rt.click("image-preview-fill-fit");
        frames(&mut rt);
        rt.update(|s, tx| {
            let lb = s.preview.as_ref().unwrap();
            assert!(lb.transform.fill_mode);
            assert!(s.preview_zoom.zoomed());
            // Manual zoom reset (e.g., `0` / `-` / `Escape` / double-click / Ctrl+Wheel).
            s.preview_zoom.fit(tx);
            let _ = tick(s, 0.2, tx);
            assert!(!s.preview_zoom.zoomed());
            assert!(!s.preview.as_ref().unwrap().transform.fill_mode, "tick must clear stale fill_mode when unzoomed");
        });
        frames(&mut rt);
        let _fill_btn2 = rect(&rt, "image-preview-fill-fit");
        rt.click("image-preview-fill-fit");
        frames(&mut rt);
        assert!(rt.state.preview.as_ref().unwrap().transform.fill_mode, "single Fill click must re-fill after manual zoom out");
        assert!(rt.state.preview_zoom.zoomed());

        // Save dialog options include CB_OPEN_AFTER_SAVE defaulting to `false`, and `webp_saved` clears `open_after_save`.
        rt.update(|s, _| {
            let lb = s.preview.as_ref().unwrap();
            let opts = save_webp_dialog_options(lb).expect("save options available for ready image");
            assert_eq!(opts.checkboxes.len(), 1);
            assert_eq!(opts.checkboxes[0].id, CB_OPEN_AFTER_SAVE);
            assert!(!opts.checkboxes[0].checked, "Open after saving must default to false");
            let seq = lb.seq;
            let lb_mut = s.preview.as_mut().unwrap();
            lb_mut.open_after_save = true;
            webp_saved(s, seq, dir.join("out.webp"), Err("disk full".into()));
            assert!(!s.preview.as_ref().unwrap().open_after_save);
        });

        // Stepping resets PreviewTransform back to (0, false).
        rt.update(|s, _| rotate(s, 1));
        rt.update(|s, _| step(s, 1));
        rt.update(|s, _| {
            let lb = s.preview.as_ref().unwrap();
            assert_eq!(lb.transform, crate::preview_svg::PreviewTransform::new());
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cloud_image_failure_uses_fetch_keyed_and_retry_evicts_failed_handle() {
        let srv = openexplorer_remote::Server {
            id: "oe-test-retry-nonexistent-id".into(),
            name: "WebDAV".into(),
            protocol: openexplorer_remote::Protocol::Dav,
            brand: None,
            host: "127.0.0.1".into(),
            port: 1,
            user: String::new(),
            root: "/".into(),
            key: None,
            host_key: None,
            cert: None,
            connections: 1,
            implicit: false,
            base_id: String::new(),
            base_path: Vec::new(),
            base: None,
        };
        let mut s = init();
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        s.waker = Some(Arc::new(|| {}));
        s.panes[0] = Pane::new(Location::Server {
            server: Box::new(srv),
            path: vec!["photos".into()],
            find: None,
        });
        s.panes[0].set_entries(Ok(vec![entry("cloud.png")]));
        s.panes[0].cursor = Some("cloud.png".into());
        s.panes[0].selected = ["cloud.png".to_string()].into();

        assert!(open(&mut s, 0));
        let first_id = match &s.preview.as_ref().unwrap().shown {
            Shown::Image(img) => img.id(),
            other => panic!("expected Shown::Image via fetch_keyed_with_limits, got failed={}", matches!(other, Shown::Failed(_))),
        };
        // Wait for the background fetch against invalid port 1 to fail.
        for _ in 0..200 {
            crate::poll(&mut s, 0.0, &mut Tx::default());
            if matches!(&s.preview.as_ref().unwrap().shown, Shown::Image(img) if img.is_ready()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        rt.frame(0.0);
        let retry_btn = rect(&rt, "image-preview-retry");
        assert!(retry_btn[2] > 0.0 && retry_btn[3] > 0.0, "Retry button must render on failed cloud image");

        // Clicking Retry evicts the failed entry and starts a fresh fetch (same key, new State handle).
        rt.update(|s, _| {
            let Shown::Image(failed_img) = &s.preview.as_ref().unwrap().shown else { panic!("expected image") };
            assert!(failed_img.error().is_some());
            assert_eq!(failed_img.id(), first_id);
        });
        rt.click("image-preview-retry");
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| {
            let lb = s.preview.as_ref().unwrap();
            assert_eq!(lb.seq, 2);
            let Shown::Image(new_img) = &lb.shown else { panic!("expected re-fetched Shown::Image") };
            assert_eq!(new_img.id(), first_id);
        });
    }
}
