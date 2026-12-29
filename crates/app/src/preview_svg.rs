//! Sandboxed SVG and SVGZ preview rasterization with `<text>` font support (`R2.6a`) and pure
//! preview rotation/fill state (`R2.6b`).
//!
//! Rasterizes SVG/SVGZ documents off the UI thread via [`rune::svg_rgba_with_options`] and
//! [`rune::encode_png_rgba8`] inside [`rune::ImageCache::fetch_keyed_with_limits`], supplying
//! isolated app/system font blobs resolved once through [`fontique::Collection`] within
//! `rune-svg`'s `64` blob / `64 MiB` bounds.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

use fontique::{Collection, CollectionOptions, FontInfo, FontStyle, Script};
use rune::{Image, ImageCache, ImageError, ImageLimits, SvgRasterOptions, svg_rgba_with_options};
use sha2::{Digest, Sha256};

use crate::model::Entry;
use crate::settings::TextFont;

/// Maximum font blobs supplied to [`SvgRasterOptions`] (matches `rune_svg::MAX_SVG_FONT_BLOBS`).
pub const MAX_FONT_BLOBS: usize = 64;
/// Maximum combined byte length across supplied SVG font blobs (matches `rune_svg::MAX_SVG_FONT_BYTES`).
pub const MAX_FONT_BYTES: usize = 64 << 20;
/// Soft cap keeping the cached SVG font bundle compact while covering sans, serif, and monospace.
const COLLECT_BLOB_CAP: usize = 32;
const COLLECT_BYTE_CAP: usize = 48 << 20;
/// Maximum SVG bytes inspected when sniffing uncompressed `<svg` headers.
const HEADER_SCAN_LIMIT: usize = 64 * 1024;

/// Cached isolated font blobs and resolved fallback family for SVG `<text>` rasterization.
#[derive(Clone, Debug)]
pub struct SvgFontBundle {
    pub blobs: Vec<Arc<[u8]>>,
    pub fallback_family: Option<String>,
}

impl SvgFontBundle {
    /// Applies collected font blobs and fallback family to `opts`, staying within `rune-svg` limits.
    pub fn apply(&self, mut opts: SvgRasterOptions) -> SvgRasterOptions {
        let mut count = 0usize;
        let mut total_bytes = 0usize;
        for blob in &self.blobs {
            if blob.is_empty() || count >= MAX_FONT_BLOBS {
                break;
            }
            let Some(next) = total_bytes.checked_add(blob.len()) else {
                break;
            };
            if next > MAX_FONT_BYTES {
                break;
            }
            opts = opts.font_bytes(Arc::clone(blob));
            count += 1;
            total_bytes = next;
        }
        if count > 0
            && let Some(family) = &self.fallback_family
        {
            opts = opts.fallback_family(family);
        }
        opts
    }
}

/// Whether `e` is an SVG or SVGZ file suitable for SVG `<text>`-aware rasterization.
pub fn is_svg_entry(e: &Entry) -> bool {
    if e.is_dir || e.mime.as_deref().is_some_and(|m| m.starts_with("application/vnd.google-apps.")) {
        return false;
    }
    let mut buf = [0u8; 8];
    matches!(e.ext_ascii_lower(&mut buf), Some("svg" | "svgz"))
        || e.mime.as_deref().is_some_and(|m| m.eq_ignore_ascii_case("image/svg+xml"))
}

/// Whether `path` carries a `.svg` or `.svgz` extension.
pub fn is_svg_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("svg") || e.eq_ignore_ascii_case("svgz"))
}

/// Whether `bytes` begin with a gzip header as used by `.svgz` documents.
pub fn is_svgz_bytes(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && bytes[0] == 0x1F && bytes[1] == 0x8B
}

/// Whether `bytes` look like an SVG (uncompressed XML root `<svg>` or gzipped SVGZ).
pub fn is_svg_bytes(bytes: &[u8]) -> bool {
    is_svg_xml_bytes(bytes) || is_svgz_bytes(bytes)
}

/// Whether uncompressed `bytes` contain an XML preamble leading to a root `<svg` or `<svg:svg` tag.
pub fn is_svg_xml_bytes(bytes: &[u8]) -> bool {
    let limit = bytes.len().min(HEADER_SCAN_LIMIT);
    let mut slice = &bytes[..limit];
    while !slice.is_empty() && std::str::from_utf8(slice).is_err() {
        slice = &slice[..slice.len() - 1];
    }
    let Ok(mut s) = std::str::from_utf8(slice) else {
        return false;
    };
    s = s.strip_prefix('\u{FEFF}').unwrap_or(s);
    loop {
        s = s.trim_start();
        if let Some(rest) = s.strip_prefix("<?") {
            let Some(end) = rest.find("?>") else {
                return false;
            };
            s = &rest[end + 2..];
        } else if let Some(rest) = s.strip_prefix("<!--") {
            let Some(end) = rest.find("-->") else {
                return false;
            };
            s = &rest[end + 3..];
        } else if s.starts_with("<!DOCTYPE") {
            let Some(end) = s.find('>') else {
                return false;
            };
            s = &s[end + 1..];
        } else {
            break;
        }
    }
    let rest = if let Some(r) = s.strip_prefix("<svg:svg") {
        r
    } else if let Some(r) = s.strip_prefix("<svg") {
        r
    } else {
        return false;
    };
    rest.as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/')
}

/// Collects and caches app/system font blobs for SVG `<text>` rendering using `text_font`.
pub fn app_font_bundle(text_font: TextFont) -> &'static SvgFontBundle {
    static SYSTEM_BUNDLE: OnceLock<SvgFontBundle> = OnceLock::new();
    static INTER_BUNDLE: OnceLock<SvgFontBundle> = OnceLock::new();
    match text_font {
        TextFont::System => SYSTEM_BUNDLE.get_or_init(|| collect_app_fonts(TextFont::System)),
        TextFont::Inter => INTER_BUNDLE.get_or_init(|| collect_app_fonts(TextFont::Inter)),
    }
}

/// Scans `fontique::Collection` for `"Inter"`, the active app sans stack, and standard SVG
/// sans/serif/monospace fallback faces, deduplicating shared `.ttc` blobs and capping strictly
/// within [`MAX_FONT_BLOBS`] / [`MAX_FONT_BYTES`].
pub fn collect_app_fonts(text_font: TextFont) -> SvgFontBundle {
    let mut collection = Collection::new(CollectionOptions {
        shared: false,
        system_fonts: true,
    });
    let mut blobs: Vec<Arc<[u8]>> = Vec::new();
    let mut seen_hashes: HashSet<[u8; 32]> = HashSet::new();
    let mut total_bytes = 0usize;
    let mut loaded_families: Vec<String> = Vec::new();

    let app_sans: Vec<String> = text_font
        .families()
        .0
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("System Font") && !s.eq_ignore_ascii_case(".SF NS"))
        .map(str::to_string)
        .collect();

    let mut candidates: Vec<String> = Vec::new();
    candidates.push("Inter".to_string());
    for name in &app_sans {
        if !candidates.iter().any(|c| c.eq_ignore_ascii_case(name)) {
            candidates.push(name.clone());
        }
    }
    for generic in [
        "Segoe UI",
        "Arial",
        "Helvetica",
        "Helvetica Neue",
        "Liberation Sans",
        "DejaVu Sans",
        "Noto Sans",
        "Ubuntu",
        "Cantarell",
        "Times New Roman",
        "Liberation Serif",
        "DejaVu Serif",
        "Noto Serif",
        "Cascadia Mono",
        "Consolas",
        "SF Mono",
        "Menlo",
        "Liberation Mono",
        "DejaVu Sans Mono",
        "Courier New",
    ] {
        if !candidates.iter().any(|c| c.eq_ignore_ascii_case(generic)) {
            candidates.push(generic.to_string());
        }
    }

    for family_name in &candidates {
        if blobs.len() >= COLLECT_BLOB_CAP || total_bytes >= COLLECT_BYTE_CAP {
            break;
        }
        collect_family_faces(
            &mut collection,
            family_name,
            &mut blobs,
            &mut seen_hashes,
            &mut total_bytes,
            &mut loaded_families,
        );
    }

    if blobs.len() < COLLECT_BLOB_CAP && total_bytes < COLLECT_BYTE_CAP {
        let fallbacks: Vec<_> = collection
            .fallback_families((Script::from_bytes(*b"Latn"), "en"))
            .take(8)
            .collect();
        for id in fallbacks {
            if blobs.len() >= COLLECT_BLOB_CAP || total_bytes >= COLLECT_BYTE_CAP {
                break;
            }
            if let Some(name) = collection.family_name(id).map(str::to_string) {
                collect_family_faces(
                    &mut collection,
                    &name,
                    &mut blobs,
                    &mut seen_hashes,
                    &mut total_bytes,
                    &mut loaded_families,
                );
            }
        }
    }

    let fallback_family = app_sans
        .iter()
        .find(|wanted| loaded_families.iter().any(|loaded| loaded.eq_ignore_ascii_case(wanted)))
        .cloned()
        .or_else(|| loaded_families.first().cloned());

    SvgFontBundle {
        blobs,
        fallback_family,
    }
}

fn collect_family_faces(
    collection: &mut Collection,
    family_name: &str,
    blobs: &mut Vec<Arc<[u8]>>,
    seen_hashes: &mut HashSet<[u8; 32]>,
    total_bytes: &mut usize,
    loaded_families: &mut Vec<String>,
) {
    let Some(family) = collection.family_by_name(family_name) else {
        return;
    };
    let canonical = family.name().to_string();
    let mut picked_indices: Vec<usize> = Vec::new();
    let fonts = family.fonts();

    // Pick regular normal, bold normal, and regular italic faces first to keep blob count lean.
    for (target_weight, target_style) in [
        (400.0f32, FontStyle::Normal),
        (700.0f32, FontStyle::Normal),
        (400.0f32, FontStyle::Italic),
    ] {
        if let Some((idx, _)) = fonts.iter().enumerate().min_by(|(_, a), (_, b)| {
            let a_style_off = a.style() != target_style;
            let b_style_off = b.style() != target_style;
            let a_w = (a.weight().value() - target_weight).abs();
            let b_w = (b.weight().value() - target_weight).abs();
            (a_style_off, a_w)
                .partial_cmp(&(b_style_off, b_w))
                .unwrap_or(std::cmp::Ordering::Equal)
        }) && !picked_indices.contains(&idx)
        {
            picked_indices.push(idx);
        }
    }

    let mut family_loaded = false;
    for idx in picked_indices {
        if blobs.len() >= COLLECT_BLOB_CAP || *total_bytes >= COLLECT_BYTE_CAP {
            break;
        }
        if push_font_info(&fonts[idx], blobs, seen_hashes, total_bytes) {
            family_loaded = true;
        }
    }
    if family_loaded && !loaded_families.iter().any(|f| f.eq_ignore_ascii_case(&canonical)) {
        loaded_families.push(canonical);
    }
}

fn push_font_info(
    info: &FontInfo,
    blobs: &mut Vec<Arc<[u8]>>,
    seen_hashes: &mut HashSet<[u8; 32]>,
    total_bytes: &mut usize,
) -> bool {
    let Some(blob) = info.load(None) else {
        return false;
    };
    let slice: &[u8] = blob.as_ref();
    if slice.is_empty() {
        return false;
    }
    let Some(next_total) = total_bytes.checked_add(slice.len()) else {
        return false;
    };
    if next_total > COLLECT_BYTE_CAP || next_total > MAX_FONT_BYTES || blobs.len() >= COLLECT_BLOB_CAP {
        return false;
    }
    let hash: [u8; 32] = Sha256::digest(slice).into();
    if !seen_hashes.insert(hash) {
        // Deduplicate `.ttc` faces sharing one underlying file while still marking the family usable.
        return true;
    }
    blobs.push(Arc::from(slice));
    *total_bytes = next_total;
    true
}

/// Builds [`SvgRasterOptions`] configured with app fonts, fallback family, and `limits`.
pub fn raster_options(max_side: u32, text_font: TextFont, limits: ImageLimits) -> SvgRasterOptions {
    let opts = SvgRasterOptions::new(max_side).limits(limits);
    app_font_bundle(text_font).apply(opts)
}

static INSTALLED_SVG_FONT: RwLock<Option<TextFont>> = RwLock::new(None);

fn rasterize_svg_rgba(
    bytes: &[u8],
    max_side: u32,
    text_font: TextFont,
    limits: ImageLimits,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    // Hold the read lock across rasterization so another worker cannot swap Rune's
    // process-wide default SVG fonts while this decode reads them.
    {
        let guard = INSTALLED_SVG_FONT.read().unwrap_or_else(|e| e.into_inner());
        if *guard == Some(text_font) {
            let (w, h, _, rgba) = rune::image::native_svg::svg_rgba_with_size_and_limits(bytes, max_side, limits)?;
            return Ok((w, h, rgba));
        }
    }
    let mut guard = INSTALLED_SVG_FONT.write().unwrap_or_else(|e| e.into_inner());
    if *guard == Some(text_font) {
        let (w, h, _, rgba) = rune::image::native_svg::svg_rgba_with_size_and_limits(bytes, max_side, limits)?;
        return Ok((w, h, rgba));
    }
    let opts = app_font_bundle(text_font).apply(SvgRasterOptions::new(0));
    if ImageCache::set_default_svg_fonts(&opts).is_ok() {
        *guard = Some(text_font);
        let (w, h, _, rgba) = rune::image::native_svg::svg_rgba_with_size_and_limits(bytes, max_side, limits)?;
        return Ok((w, h, rgba));
    }
    drop(guard);
    let opts = raster_options(max_side, text_font, limits);
    svg_rgba_with_options(bytes, &opts)
}

/// Rasterizes an SVG/SVGZ byte slice into PNG bytes using explicit `opts`, suitable for
/// [`ImageCache::fetch_keyed_with_limits`].
#[cfg(test)]
pub fn rasterize_svg_png_with_options(
    bytes: &[u8],
    opts: &SvgRasterOptions,
) -> Result<Arc<[u8]>, ImageError> {
    let (w, h, rgba) = svg_rgba_with_options(bytes, opts)?;
    let png = rune::encode_png_rgba8(w, h, &rgba)?;
    Ok(Arc::from(png))
}

/// Rasterizes an SVG/SVGZ byte slice into PNG bytes with the app's font bundle for `text_font`.
#[cfg(test)]
pub fn rasterize_svg_png(
    bytes: &[u8],
    max_side: u32,
    text_font: TextFont,
    limits: ImageLimits,
) -> Result<Arc<[u8]>, ImageError> {
    let (w, h, rgba) = rasterize_svg_rgba(bytes, max_side, text_font, limits)?;
    let png = rune::encode_png_rgba8(w, h, &rgba)?;
    Ok(Arc::from(png))
}

/// Rasterizes an SVG/SVGZ byte slice into Rune's cache without PNG DEFLATE round-trip when it fits
/// inside `max_encoded_bytes`, falling back to PNG for oversized rasters.
pub fn rasterize_svg_for_cache(
    bytes: &[u8],
    max_side: u32,
    text_font: TextFont,
    limits: ImageLimits,
    max_encoded_bytes: usize,
) -> Result<Arc<[u8]>, ImageError> {
    let (w, h, rgba) = rasterize_svg_rgba(bytes, max_side, text_font, limits)?;
    crate::preview::encode_rgba_for_cache(w, h, &rgba, max_encoded_bytes)
}

/// Loads in-memory SVG/SVGZ bytes via [`ImageCache::fetch_keyed_with_limits`] using isolated app
/// fonts for `<text>` / `<tspan>` rendering off the UI thread.
pub fn load_svg_bytes(
    images: &ImageCache,
    bytes: Arc<[u8]>,
    max_side: u32,
    text_font: TextFont,
    limits: ImageLimits,
) -> Image {
    let mut hasher = Sha256::new();
    hasher.update(b"oe-svg-bytes-v1\0");
    hasher.update(max_side.to_le_bytes());
    hasher.update([match text_font {
        TextFont::System => 0u8,
        TextFont::Inter => 1u8,
    }]);
    hasher.update(&bytes);
    let key: [u8; 32] = hasher.finalize().into();
    images.fetch_keyed_with_limits(key, limits, move |max_bytes| {
        rasterize_svg_for_cache(&bytes, max_side, text_font, limits, max_bytes)
    })
}

/// Loads a local SVG/SVGZ file via [`ImageCache::fetch_keyed_with_limits`] using caller-supplied
/// `len` and `modified_secs` for cache invalidation without blocking the UI thread on metadata.
pub fn load_svg_file(
    images: &ImageCache,
    path: PathBuf,
    len: u64,
    modified_secs: Option<u64>,
    max_side: u32,
    text_font: TextFont,
    limits: ImageLimits,
) -> Image {
    let mut hasher = Sha256::new();
    hasher.update(b"oe-svg-file-v1\0");
    hasher.update(path.as_os_str().as_encoded_bytes());
    hasher.update(max_side.to_le_bytes());
    hasher.update([match text_font {
        TextFont::System => 0u8,
        TextFont::Inter => 1u8,
    }]);
    hasher.update(len.to_le_bytes());
    if let Some(secs) = modified_secs {
        hasher.update(secs.to_le_bytes());
    }
    let key: [u8; 32] = hasher.finalize().into();
    images.fetch_keyed_with_limits(key, limits, move |max_bytes| {
        let file = std::fs::File::open(&path).map_err(|e| ImageError(e.to_string()))?;
        if file.metadata().is_ok_and(|m| m.len() > max_bytes as u64) {
            return Err(ImageError("SVG exceeds decoded pixel budget".into()));
        }
        let mut bytes = Vec::new();
        file.take((max_bytes as u64).saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|e| ImageError(e.to_string()))?;
        if bytes.len() > max_bytes {
            return Err(ImageError("SVG exceeds decoded pixel budget".into()));
        }
        rasterize_svg_for_cache(&bytes, max_side, text_font, limits, max_bytes)
    })
}

/// Image orientation and Fill/Fit toggle state for the Space preview (`R2.6b`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PreviewTransform {
    /// Clockwise 90-degree quarter turns in `0..4`.
    pub quarter_turns: u8,
    /// When `true`, zooms to fill the preview viewport edge-to-edge; when `false`, fits inside.
    pub fill_mode: bool,
}

impl PreviewTransform {
    pub const fn new() -> Self {
        Self {
            quarter_turns: 0,
            fill_mode: false,
        }
    }

    /// Rotates 90 degrees clockwise (`0 -> 1 -> 2 -> 3 -> 0`).
    pub fn rotate_cw(&mut self) {
        self.quarter_turns = (self.quarter_turns + 1) % 4;
    }

    /// Rotates 90 degrees counter-clockwise (`0 -> 3 -> 2 -> 1 -> 0`).
    pub fn rotate_ccw(&mut self) {
        self.quarter_turns = (self.quarter_turns + 3) % 4;
    }

    /// Toggles between Fit (`false`) and Fill (`true`), returning the new state.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn toggle_fill(&mut self) -> bool {
        self.fill_mode = !self.fill_mode;
        self.fill_mode
    }

    /// Resets rotation and Fill/Fit back to default Fit unrotated orientation.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Whether the image is currently rotated away from `0` degrees.
    pub const fn is_rotated(self) -> bool {
        !self.quarter_turns.is_multiple_of(4)
    }

    /// Returns natural dimensions `[w, h]` after applying `quarter_turns`, swapping `[h, w]` on
    /// odd turns (`90°` / `270°`).
    #[cfg_attr(not(test), allow(dead_code))]
    pub const fn natural_size(self, w: f32, h: f32) -> [f32; 2] {
        if self.quarter_turns % 2 == 1 {
            [h, w]
        } else {
            [w, h]
        }
    }

    /// Computes the fit-relative scale required for Fill (cover) mode inside `body` (`[x, y, w, h]`)
    /// given the `fitted` dimensions (`[fw, fh]`).
    pub fn cover_scale(self, body: [f32; 4], fitted: [f32; 2]) -> f32 {
        let sx = body[2].max(1.0) / fitted[0].max(1.0);
        let sy = body[3].max(1.0) / fitted[1].max(1.0);
        sx.max(sy).max(1.0)
    }
}

/// Rotates an RGBA8 pixel buffer by `turns * 90°` clockwise, returning `(rotated_rgba, new_w, new_h)`.
pub fn rotate_rgba90(rgba: &[u8], w: u32, h: u32, turns: u8) -> (Vec<u8>, u32, u32) {
    let turns = turns % 4;
    let Some(expected) = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4)) else {
        return (Vec::new(), 0, 0);
    };
    if w == 0 || h == 0 || rgba.len() < expected {
        return (Vec::new(), w, h);
    }
    if turns == 0 {
        return (rgba[..expected].to_vec(), w, h);
    }
    let (nw, nh) = if turns % 2 == 1 { (h, w) } else { (w, h) };
    let mut out = vec![0u8; expected];
    let w_us = w as usize;
    let h_us = h as usize;
    let nw_us = nw as usize;
    let nh_us = nh as usize;
    for y in 0..h_us {
        for x in 0..w_us {
            let (dx, dy) = match turns {
                1 => (h_us - 1 - y, x),
                2 => (w_us - 1 - x, h_us - 1 - y),
                3 => (y, w_us - 1 - x),
                _ => unreachable!(),
            };
            let src = (y * w_us + x) * 4;
            let dst = (dy * nw_us + dx) * 4;
            debug_assert!(dy < nh_us && dx < nw_us);
            out[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
        }
    }
    (out, nw, nh)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, is_dir: bool) -> Entry {
        Entry {
            id: name.to_string(),
            name: name.to_string(),
            is_dir,
            size: Some(256),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        }
    }

    fn be16(out: &mut Vec<u8>, v: u16) {
        out.extend_from_slice(&v.to_be_bytes());
    }

    fn be32(out: &mut Vec<u8>, v: u32) {
        out.extend_from_slice(&v.to_be_bytes());
    }

    fn sfnt_checksum(data: &[u8]) -> u32 {
        let mut sum = 0u32;
        let (chunks, rem) = data.as_chunks::<4>();
        for c in chunks {
            sum = sum.wrapping_add(u32::from_be_bytes(*c));
        }
        if !rem.is_empty() {
            let mut tail = [0u8; 4];
            tail[..rem.len()].copy_from_slice(rem);
            sum = sum.wrapping_add(u32::from_be_bytes(tail));
        }
        sum
    }

    /// Minimal self-contained TrueType font covering printable ASCII so `<text>` tests never depend
    /// on host fonts even in stripped CI containers, while also testing `collect_app_fonts`.
    fn synthetic_ttf(family: &str) -> Vec<u8> {
        const UPEM: u16 = 1000;
        const NUM_GLYPHS: u16 = 3;
        let (x0, y0, x1, y1): (i16, i16, i16, i16) = (80, 0, 520, 720);

        let mut os2 = Vec::with_capacity(96);
        for v in [4u16, UPEM, 400, 5, 0] {
            be16(&mut os2, v);
        }
        for v in [650u16, 600, 0, 75, 650, 600, 0, 350, 50, 300] {
            be16(&mut os2, v);
        }
        be16(&mut os2, 0);
        os2.extend_from_slice(&[0u8; 10]);
        be32(&mut os2, 1);
        be32(&mut os2, 0);
        be32(&mut os2, 0);
        be32(&mut os2, 0);
        os2.extend_from_slice(b"OE__");
        for v in [0x0040u16, 0x0020, 0x007E, 800, (-200i16) as u16, 0, 800, 200] {
            be16(&mut os2, v);
        }
        be32(&mut os2, 1);
        be32(&mut os2, 0);
        for v in [500u16, 700, 0, 0x0020, 1] {
            be16(&mut os2, v);
        }

        let glyph_count = (0x007Eu16 - 0x0020u16) + 1;
        let subtable_len = 14u16 + 4 + 2 + 4 + 4 + 4 + glyph_count * 2;
        let mut cmap = Vec::with_capacity(20 + usize::from(subtable_len));
        be16(&mut cmap, 0);
        be16(&mut cmap, 2);
        be16(&mut cmap, 0);
        be16(&mut cmap, 3);
        be32(&mut cmap, 20);
        be16(&mut cmap, 3);
        be16(&mut cmap, 1);
        be32(&mut cmap, 20);
        be16(&mut cmap, 4);
        be16(&mut cmap, subtable_len);
        be16(&mut cmap, 0);
        be16(&mut cmap, 4);
        be16(&mut cmap, 4);
        be16(&mut cmap, 1);
        be16(&mut cmap, 0);
        be16(&mut cmap, 0x007E);
        be16(&mut cmap, 0xFFFF);
        be16(&mut cmap, 0);
        be16(&mut cmap, 0x0020);
        be16(&mut cmap, 0xFFFF);
        be16(&mut cmap, 0);
        be16(&mut cmap, 1);
        be16(&mut cmap, 4);
        be16(&mut cmap, 0);
        be16(&mut cmap, 1);
        for _ in 0x0021u16..=0x007E {
            be16(&mut cmap, 2);
        }

        let mut glyf = Vec::with_capacity(36);
        be16(&mut glyf, 1);
        be16(&mut glyf, x0 as u16);
        be16(&mut glyf, y0 as u16);
        be16(&mut glyf, x1 as u16);
        be16(&mut glyf, y1 as u16);
        be16(&mut glyf, 3);
        be16(&mut glyf, 0);
        glyf.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]);
        for dx in [x0, 0, x1 - x0, 0] {
            be16(&mut glyf, dx as u16);
        }
        for dy in [y0, y1 - y0, 0, y0 - y1] {
            be16(&mut glyf, dy as u16);
        }
        while glyf.len() % 4 != 0 {
            glyf.push(0);
        }

        let mut head = Vec::with_capacity(54);
        be32(&mut head, 0x0001_0000);
        be32(&mut head, 0x0001_0000);
        be32(&mut head, 0);
        be32(&mut head, 0x5F0F_3CF5);
        be16(&mut head, 0x0003);
        be16(&mut head, UPEM);
        head.extend_from_slice(&[0u8; 16]);
        be16(&mut head, 0);
        be16(&mut head, (-200i16) as u16);
        be16(&mut head, UPEM);
        be16(&mut head, 800);
        be16(&mut head, 0);
        be16(&mut head, 8);
        be16(&mut head, 2);
        be16(&mut head, 1);
        be16(&mut head, 0);

        let mut hhea = Vec::with_capacity(36);
        be32(&mut hhea, 0x0001_0000);
        be16(&mut hhea, 800);
        be16(&mut hhea, (-200i16) as u16);
        be16(&mut hhea, 0);
        be16(&mut hhea, UPEM);
        be16(&mut hhea, 0);
        be16(&mut hhea, 0);
        be16(&mut hhea, x1 as u16);
        be16(&mut hhea, 1);
        for _ in 0..6 {
            be16(&mut hhea, 0);
        }
        be16(&mut hhea, 0);
        be16(&mut hhea, NUM_GLYPHS);

        let mut hmtx = Vec::with_capacity(12);
        be16(&mut hmtx, 500);
        be16(&mut hmtx, 0);
        be16(&mut hmtx, 500);
        be16(&mut hmtx, 0);
        be16(&mut hmtx, UPEM);
        be16(&mut hmtx, x0 as u16);

        let mut loca = Vec::with_capacity(16);
        be32(&mut loca, 0);
        be32(&mut loca, 0);
        be32(&mut loca, 0);
        be32(&mut loca, glyf.len() as u32);

        let mut maxp = Vec::with_capacity(32);
        be32(&mut maxp, 0x0001_0000);
        be16(&mut maxp, NUM_GLYPHS);
        be16(&mut maxp, 4);
        be16(&mut maxp, 1);
        for _ in 0..11 {
            be16(&mut maxp, 0);
        }

        let full_name = format!("{family} Regular");
        let ps_name = format!("{}-Regular", family.replace(' ', ""));
        let entries: [(u16, &str); 4] = [(1, family), (2, "Regular"), (4, &full_name), (6, &ps_name)];
        let mut strings = Vec::new();
        let header_len = 6u16 + 12 * entries.len() as u16;
        let mut name = Vec::new();
        be16(&mut name, 0);
        be16(&mut name, entries.len() as u16);
        be16(&mut name, header_len);
        for (id, s) in entries {
            let start = strings.len() as u16;
            for u in s.encode_utf16() {
                be16(&mut strings, u);
            }
            let len = strings.len() as u16 - start;
            be16(&mut name, 3);
            be16(&mut name, 1);
            be16(&mut name, 0x0409);
            be16(&mut name, id);
            be16(&mut name, len);
            be16(&mut name, start);
        }
        name.extend_from_slice(&strings);

        let mut post = Vec::with_capacity(32);
        be32(&mut post, 0x0003_0000);
        be32(&mut post, 0);
        be16(&mut post, (-100i16) as u16);
        be16(&mut post, 50);
        for _ in 0..5 {
            be32(&mut post, 0);
        }

        let tables: [(&[u8; 4], Vec<u8>); 10] = [
            (b"OS/2", os2),
            (b"cmap", cmap),
            (b"glyf", glyf),
            (b"head", head),
            (b"hhea", hhea),
            (b"hmtx", hmtx),
            (b"loca", loca),
            (b"maxp", maxp),
            (b"name", name),
            (b"post", post),
        ];
        let num_tables = tables.len() as u16;
        let mut out = Vec::new();
        be32(&mut out, 0x0001_0000);
        be16(&mut out, num_tables);
        be16(&mut out, 128);
        be16(&mut out, 3);
        be16(&mut out, num_tables * 16 - 128);
        let mut offset = 12u32 + 16 * u32::from(num_tables);
        let mut head_offset = 0usize;
        for (tag, data) in &tables {
            if *tag == b"head" {
                head_offset = offset as usize;
            }
            out.extend_from_slice(*tag);
            be32(&mut out, sfnt_checksum(data));
            be32(&mut out, offset);
            be32(&mut out, data.len() as u32);
            offset += (data.len() as u32).div_ceil(4) * 4;
        }
        for (_, data) in &tables {
            out.extend_from_slice(data);
            while out.len() % 4 != 0 {
                out.push(0);
            }
        }
        let check_adj = 0xB1B0_AFBAu32.wrapping_sub(sfnt_checksum(&out));
        out[head_offset + 8..head_offset + 12].copy_from_slice(&check_adj.to_be_bytes());
        out
    }

    #[test]
    fn svg_detection_matches_xml_svgz_paths_and_entries() {
        assert!(is_svg_bytes(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"));
        assert!(is_svg_bytes(b"\xEF\xBB\xBF<?xml version=\"1.0\"?><!-- c --><svg width=\"10\" height=\"10\"></svg>"));
        assert!(is_svg_bytes(b"<!DOCTYPE svg><svg:svg width=\"10\" height=\"10\"/>"));
        assert!(is_svg_bytes(&[0x1F, 0x8B, 0x08, 0x00]));
        assert!(!is_svg_bytes(b"\x89PNG\r\n\x1A\n"));
        assert!(!is_svg_bytes(b"<html><body>not svg</body></html>"));

        assert!(is_svg_path(Path::new("icon.SVG")));
        assert!(is_svg_path(Path::new("chart.svgz")));
        assert!(!is_svg_path(Path::new("photo.png")));

        assert!(is_svg_entry(&entry("diagram.svg", false)));
        assert!(is_svg_entry(&entry("diagram.SVGZ", false)));
        assert!(!is_svg_entry(&entry("folder.svg", true)));
        let gdoc = Entry {
            mime: Some("application/vnd.google-apps.drawing".into()),
            ..entry("drawing.svg", false)
        };
        assert!(!is_svg_entry(&gdoc));
    }

    #[test]
    fn svg_with_text_renders_non_empty_glyph_ink_pixels() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="80" viewBox="0 0 200 80">
            <text x="10" y="40" font-size="28" fill="#d02020">Hello</text>
        </svg>"##;

        // 1. Verify isolated synthetic font path always draws visible ink in the glyph region.
        let ttf = synthetic_ttf("OpenExplorerTestSans");
        let opts = SvgRasterOptions::new(200)
            .font_bytes(ttf)
            .fallback_family("OpenExplorerTestSans")
            .limits(ImageLimits::new());
        let png = rasterize_svg_png_with_options(svg, &opts).expect("SVG <text> PNG rasterization must succeed");
        let (w, h, rgba) = rune::image::png_rgba_bytes(&png).expect("encoded PNG must decode");
        assert_eq!((w, h), (200, 80));
        let mut ink_pixels = 0usize;
        for y in 12..46u32 {
            for x in 10..150u32 {
                let idx = ((y * w + x) * 4) as usize;
                if rgba[idx + 3] > 128 && rgba[idx] > 150 {
                    ink_pixels += 1;
                }
            }
        }
        assert!(ink_pixels > 50, "expected glyph ink pixels inside <text> box, got {ink_pixels}");

        // 2. Verify app fontique bundle respects bounds and renders `<text>` when system fonts exist.
        let bundle = app_font_bundle(TextFont::System);
        assert!(bundle.blobs.len() <= MAX_FONT_BLOBS);
        let total: usize = bundle.blobs.iter().map(|b| b.len()).sum();
        assert!(total <= MAX_FONT_BYTES);
        if !bundle.blobs.is_empty() {
            let cache = ImageCache::new(Arc::new(|| {}));
            let img = load_svg_bytes(&cache, Arc::from(svg.as_slice()), 200, TextFont::System, ImageLimits::new());
            img.wait().expect("ImageCache SVG <text> load must succeed");
            assert_eq!(img.intrinsic_size(), Some([200.0, 80.0]));
            let (cw, ch, crgba) = img.pixels().to_rgba().expect("decoded pixels available");
            assert_eq!((cw, ch), (200, 80));
            let non_blank = crgba.as_chunks::<4>().0.iter().filter(|px| px[3] > 0).count();
            assert!(non_blank > 20, "app fontique bundle must draw visible <text> glyphs");
        }
    }

    #[test]
    fn preview_transform_rotates_and_toggles_fill_mode() {
        let mut tf = PreviewTransform::new();
        assert_eq!(tf.quarter_turns, 0);
        assert!(!tf.fill_mode);
        assert!(!tf.is_rotated());
        assert_eq!(tf.natural_size(800.0, 400.0), [800.0, 400.0]);

        tf.rotate_cw();
        assert_eq!(tf.quarter_turns, 1);
        assert!(tf.is_rotated());
        assert_eq!(tf.natural_size(800.0, 400.0), [400.0, 800.0]);

        tf.rotate_cw();
        assert_eq!(tf.quarter_turns, 2);
        assert_eq!(tf.natural_size(800.0, 400.0), [800.0, 400.0]);

        tf.rotate_cw();
        assert_eq!(tf.quarter_turns, 3);
        assert_eq!(tf.natural_size(800.0, 400.0), [400.0, 800.0]);

        tf.rotate_cw();
        assert_eq!(tf.quarter_turns, 0);
        assert!(!tf.is_rotated());

        tf.rotate_ccw();
        assert_eq!(tf.quarter_turns, 3);
        tf.rotate_ccw();
        assert_eq!(tf.quarter_turns, 2);
        tf.rotate_ccw();
        assert_eq!(tf.quarter_turns, 1);
        tf.rotate_ccw();
        assert_eq!(tf.quarter_turns, 0);

        assert!(tf.toggle_fill());
        assert!(tf.fill_mode);
        let scale = tf.cover_scale([0.0, 0.0, 1000.0, 600.0], [800.0, 600.0]);
        assert!((scale - 1.25).abs() < 1e-5);
        assert!(!tf.toggle_fill());
        assert!(!tf.fill_mode);

        tf.rotate_cw();
        let _ = tf.toggle_fill();
        tf.reset();
        assert_eq!(tf, PreviewTransform::default());
    }

    #[test]
    fn rotate_rgba90_rotates_pixels_accurately_for_all_turns() {
        // 2x3 image:
        // row 0: [R, G]
        // row 1: [B, W]
        // row 2: [C, Y]
        let r = [255, 0, 0, 255];
        let g = [0, 255, 0, 255];
        let b = [0, 0, 255, 255];
        let w = [255, 255, 255, 255];
        let c = [0, 255, 255, 255];
        let y = [255, 255, 0, 255];
        let src: Vec<u8> = [r, g, b, w, c, y].concat();

        let (p0, w0, h0) = rotate_rgba90(&src, 2, 3, 0);
        assert_eq!((w0, h0), (2, 3));
        assert_eq!(p0, src);

        // 90 deg CW -> 3x2:
        // row 0: [C, B, R]
        // row 1: [Y, W, G]
        let (p1, w1, h1) = rotate_rgba90(&src, 2, 3, 1);
        assert_eq!((w1, h1), (3, 2));
        assert_eq!(p1, [c, b, r, y, w, g].concat());

        // 180 deg -> 2x3:
        // row 0: [Y, C]
        // row 1: [W, B]
        // row 2: [G, R]
        let (p2, w2, h2) = rotate_rgba90(&src, 2, 3, 2);
        assert_eq!((w2, h2), (2, 3));
        assert_eq!(p2, [y, c, w, b, g, r].concat());

        // 270 deg CW (90 deg CCW) -> 3x2:
        // row 0: [G, W, Y]
        // row 1: [R, B, C]
        let (p3, w3, h3) = rotate_rgba90(&src, 2, 3, 3);
        assert_eq!((w3, h3), (3, 2));
        assert_eq!(p3, [g, w, y, r, b, c].concat());

        // 4 x 90 deg CW round-trips back to original.
        let (round, rw, rh) = rotate_rgba90(&p3, w3, h3, 1);
        assert_eq!((rw, rh), (2, 3));
        assert_eq!(round, src);
    }
}
