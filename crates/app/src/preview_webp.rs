//! WebP lossless export and multi-format clipboard offer helpers for Quick Preview
//! (`crates/app/src/preview.rs` and `crates/app/src/preview_pdf.rs`).
//!
//! Encoding runs exclusively on background threads (`crate::background` or the PDF render
//! worker), never on the UI thread.

use std::borrow::Cow;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use openexplorer_i18n::{t, tr};

/// Maximum width or height used for lossless WebP export (`16,383` px; `VP8L` allows `16,384`
/// minus 14-bit wrap in `image-webp 0.2.4` decoder `(1 + header) & 0x3FFF`).
pub const MAX_WEBP_SIDE: u32 = 16_383;

/// Maximum straight-alpha RGBA8 input buffer passed to `rune::image::encode_webp_lossless`
/// (`64 MiB`, matching `rune-image`'s encoder budget).
pub const MAX_WEBP_RGBA_BYTES: usize = 64 * 1024 * 1024;

/// Maximum payload bytes per MIME format accepted by `rune::ClipboardOffer` (`32 MiB`).
pub const MAX_FORMAT_BYTES: usize = rune::clipboard::MAX_FORMAT_BYTES;

pub const MIME_WEBP: &str = "image/webp";
pub const MIME_PNG: &str = "image/png";
#[cfg(target_os = "macos")]
const UTI_WEBP: &str = "org.webmproject.webp";

static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(1);

fn webp_error(err: impl std::fmt::Display) -> String {
    tr!("preview.webp_error", error = err)
}

fn expected_rgba_len(w: u32, h: u32) -> Option<usize> {
    usize::try_from(w)
        .ok()
        .and_then(|w| usize::try_from(h).ok().and_then(|h| w.checked_mul(h)?.checked_mul(4)))
}

/// Returns whether `bytes` starts with a valid `RIFF....WEBP` container header.
pub fn is_valid_webp(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
}

/// Computes proportional `(width, height)` fitting within `MAX_WEBP_SIDE` per side and
/// `MAX_WEBP_RGBA_BYTES` total RGBA8 bytes (`<= 64 MiB`).
fn fit_dimensions_to_limits(w: u32, h: u32) -> (u32, u32) {
    if w <= MAX_WEBP_SIDE
        && h <= MAX_WEBP_SIDE
        && u64::from(w) * u64::from(h) * 4 <= MAX_WEBP_RGBA_BYTES as u64
    {
        return (w, h);
    }
    let side_scale = f64::from(MAX_WEBP_SIDE) / f64::from(w.max(h));
    let max_pixels = (MAX_WEBP_RGBA_BYTES / 4) as f64;
    let cur_pixels = f64::from(w) * f64::from(h);
    let pixel_scale = if cur_pixels > max_pixels {
        (max_pixels / cur_pixels).sqrt()
    } else {
        1.0
    };
    let scale = side_scale.min(pixel_scale).min(1.0);
    let mut nw = ((f64::from(w) * scale).floor() as u32).clamp(1, MAX_WEBP_SIDE);
    let mut nh = ((f64::from(h) * scale).floor() as u32).clamp(1, MAX_WEBP_SIDE);
    while u64::from(nw) * u64::from(nh) * 4 > MAX_WEBP_RGBA_BYTES as u64 {
        if nw >= nh && nw > 1 {
            nw -= 1;
        } else if nh > 1 {
            nh -= 1;
        } else {
            break;
        }
    }
    (nw, nh)
}

fn resize_rgba(w: u32, h: u32, rgba: &[u8], nw: u32, nh: u32) -> Result<Vec<u8>, String> {
    let img = image::RgbaImage::from_raw(w, h, rgba.to_vec())
        .ok_or_else(|| webp_error(t!("preview.couldnt_read_this_image")))?;
    let resized = image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle);
    Ok(resized.into_raw())
}

fn prepare_rgba(w: u32, h: u32, rgba: &[u8]) -> Result<(u32, u32, Cow<'_, [u8]>), String> {
    if w == 0 || h == 0 || expected_rgba_len(w, h) != Some(rgba.len()) {
        // Delegate invalid-dimension/length reporting to Rune's WebP validator.
        rune::image::encode_webp_lossless(w, h, rgba).map_err(webp_error)?;
        return Err(webp_error(t!("preview.couldnt_read_this_image")));
    }
    let (nw, nh) = fit_dimensions_to_limits(w, h);
    if (nw, nh) == (w, h) {
        return Ok((w, h, Cow::Borrowed(rgba)));
    }
    let resized = resize_rgba(w, h, rgba, nw, nh)?;
    Ok((nw, nh, Cow::Owned(resized)))
}

fn encode_valid_webp(w: u32, h: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let bytes = rune::image::encode_webp_lossless(w, h, rgba).map_err(webp_error)?;
    if !is_valid_webp(&bytes) {
        return Err(webp_error(t!("preview.couldnt_read_this_image")));
    }
    Ok(bytes)
}

fn next_downsampled_size_for_budget(
    cur_w: u32,
    cur_h: u32,
    encoded_len: usize,
    budget: usize,
) -> Option<(u32, u32)> {
    if encoded_len <= budget || (cur_w == 1 && cur_h == 1) {
        return None;
    }
    let ratio = (budget as f64 / encoded_len as f64).sqrt() * 0.9;
    let next_w = ((f64::from(cur_w) * ratio).floor() as u32).clamp(1, cur_w);
    let next_h = ((f64::from(cur_h) * ratio).floor() as u32).clamp(1, cur_h);
    if next_w == cur_w && next_h == cur_h {
        Some(((cur_w / 2).max(1), (cur_h / 2).max(1)))
    } else {
        Some((next_w, next_h))
    }
}

/// Encodes straight-alpha sRGB RGBA8 pixels (`w * h * 4` bytes) into a lossless WebP (`VP8L`)
/// buffer, proportionally downsampling oversized images (`> 16,383 px` a side or `> 64 MiB` RGBA)
/// so export succeeds cleanly.
pub fn encode_rgba_to_webp(w: u32, h: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let (ew, eh, buf) = prepare_rgba(w, h, rgba)?;
    encode_valid_webp(ew, eh, &buf)
}

/// Encodes straight-alpha sRGB RGBA8 pixels for clipboard copy off the UI thread.
///
/// Enforces [`MAX_FORMAT_BYTES`] (`32 MiB`) on the WebP payload (downsampling if needed, or
/// returning a localized `preview.webp_error` if still oversized) and produces an optional PNG
/// fallback iff the PNG fits within `MAX_FORMAT_BYTES`.
pub fn encode_rgba_to_webp_and_png(
    w: u32,
    h: u32,
    rgba: &[u8],
) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    let (mut cur_w, mut cur_h, mut cur_buf) = prepare_rgba(w, h, rgba)?;
    let mut webp = encode_valid_webp(cur_w, cur_h, &cur_buf)?;
    for _ in 0..4 {
        let Some((next_w, next_h)) =
            next_downsampled_size_for_budget(cur_w, cur_h, webp.len(), MAX_FORMAT_BYTES)
        else {
            break;
        };
        let resized = resize_rgba(cur_w, cur_h, &cur_buf, next_w, next_h)?;
        cur_w = next_w;
        cur_h = next_h;
        cur_buf = Cow::Owned(resized);
        webp = encode_valid_webp(cur_w, cur_h, &cur_buf)?;
    }
    if webp.len() > MAX_FORMAT_BYTES {
        return Err(webp_error(format!("> {} MB", MAX_FORMAT_BYTES >> 20)));
    }
    let png = rune::ClipboardImage::from_rgba(cur_w, cur_h, &cur_buf)
        .map(|img| img.png().to_vec())
        .filter(|bytes| bytes.len() <= MAX_FORMAT_BYTES);
    Ok((webp, png))
}

/// Builds a multi-format [`rune::ClipboardOffer`] carrying `"image/webp"` (plus
/// `"org.webmproject.webp"` on macOS) and an optional `"image/png"` fallback, refusing any
/// WebP payload exceeding [`MAX_FORMAT_BYTES`] instead of silently dropping it.
pub fn build_clipboard_offer(
    webp: Arc<[u8]>,
    png: Option<Arc<[u8]>>,
) -> Result<rune::ClipboardOffer, String> {
    if webp.is_empty() || !is_valid_webp(&webp) {
        return Err(webp_error(t!("preview.couldnt_read_this_image")));
    }
    if webp.len() > MAX_FORMAT_BYTES {
        return Err(webp_error(format!("> {} MB", MAX_FORMAT_BYTES >> 20)));
    }
    let mut offer = rune::ClipboardOffer::new().mime(MIME_WEBP, webp.to_vec());
    #[cfg(target_os = "macos")]
    {
        offer = offer.mime(UTI_WEBP, webp.to_vec());
    }
    if let Some(png) = png.filter(|bytes| !bytes.is_empty() && bytes.len() <= MAX_FORMAT_BYTES) {
        offer = offer.mime(MIME_PNG, png.to_vec());
    }
    Ok(offer)
}

/// Suggests the default `.webp` export filename for an image or a 1-based PDF page.
pub fn suggested_webp_name(entry_name: &str, pdf_page_1based: Option<usize>) -> String {
    let stem = Path::new(entry_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("image");
    match pdf_page_1based {
        Some(page) => {
            let page = page.max(1);
            format!("{}.webp", tr!("preview.webp_pdf_name", stem = stem, page = page))
        }
        None => format!("{stem}.webp"),
    }
}

/// Atomically writes encoded WebP `bytes` to `path` via a sibling temporary file and rename.
pub fn write_webp_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if !is_valid_webp(bytes) {
        return Err(webp_error(t!("preview.couldnt_read_this_image")));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let seq = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".openexplorer-webp-{}-{seq}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(webp_error(err));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_rgba(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
        for y in 0..h {
            for x in 0..w {
                let r = ((x * 53 + y * 17) % 256) as u8;
                let g = ((x * 29 + y * 71) % 256) as u8;
                let b = ((x * 97 + y * 43) % 256) as u8;
                let a = match (x + y) % 3 {
                    0 => 255,
                    1 => 128,
                    _ => 0,
                };
                out.extend_from_slice(&[r, g, b, a]);
            }
        }
        out
    }

    #[test]
    fn encode_rgba_to_webp_emits_valid_riff_webp_and_roundtrips_pixels() {
        for (w, h) in [(1, 1), (4, 3), (17, 13)] {
            let rgba = sample_rgba(w, h);
            let webp = encode_rgba_to_webp(w, h, &rgba).expect("encode lossless WebP");
            assert!(is_valid_webp(&webp));
            assert_eq!(&webp[0..4], b"RIFF");
            assert_eq!(&webp[8..12], b"WEBP");

            let decoded = image::load_from_memory_with_format(&webp, image::ImageFormat::WebP)
                .expect("decode WebP with image crate");
            let decoded_rgba = decoded.to_rgba8();
            assert_eq!(decoded_rgba.dimensions(), (w, h));
            assert_eq!(decoded_rgba.as_raw(), &rgba, "round-trip pixels must match ({w}x{h})");
        }
    }

    #[test]
    fn encode_rgba_to_webp_rejects_invalid_inputs() {
        assert!(!is_valid_webp(b""));
        assert!(!is_valid_webp(b"RIFF1234PNG "));
        assert!(encode_rgba_to_webp(0, 0, &[]).is_err());
        assert!(encode_rgba_to_webp(0, 4, &[]).is_err());
        assert!(encode_rgba_to_webp(4, 0, &[]).is_err());
        assert!(encode_rgba_to_webp(2, 2, &[0u8; 15]).is_err());
        assert!(encode_rgba_to_webp(2, 2, &[0u8; 17]).is_err());
        assert!(encode_rgba_to_webp(u32::MAX, u32::MAX, &[]).is_err());
    }

    #[test]
    fn encode_rgba_to_webp_downsamples_oversized_dimensions_and_byte_budgets() {
        let wide_rgba = vec![200u8; 16_385 * 2 * 4];
        let wide_webp = encode_rgba_to_webp(16_385, 2, &wide_rgba).expect("downsample >16384 width");
        assert!(is_valid_webp(&wide_webp));
        let wide_decoded = image::load_from_memory_with_format(&wide_webp, image::ImageFormat::WebP)
            .expect("decode downsampled wide WebP")
            .to_rgba8();
        assert!(wide_decoded.width() <= MAX_WEBP_SIDE && wide_decoded.width() >= 1);
        assert!(wide_decoded.height() <= MAX_WEBP_SIDE && wide_decoded.height() >= 1);

        let tall_rgba = vec![150u8; 2 * 16_385 * 4];
        let tall_webp = encode_rgba_to_webp(2, 16_385, &tall_rgba).expect("downsample >16384 height");
        assert!(is_valid_webp(&tall_webp));
        let tall_decoded = image::load_from_memory_with_format(&tall_webp, image::ImageFormat::WebP)
            .expect("decode downsampled tall WebP")
            .to_rgba8();
        assert!(tall_decoded.width() <= MAX_WEBP_SIDE && tall_decoded.height() <= MAX_WEBP_SIDE);

        // 4097 x 4097 RGBA8 exceeds 64 MiB (67,141,636 > 67,108,864) and must scale down cleanly.
        let over_64_rgba = vec![42u8; 4097 * 4097 * 4];
        let over_64_webp = encode_rgba_to_webp(4097, 4097, &over_64_rgba).expect("downsample >64 MiB");
        assert!(is_valid_webp(&over_64_webp));
        let over_64_decoded = image::load_from_memory_with_format(&over_64_webp, image::ImageFormat::WebP)
            .expect("decode downsampled >64 MiB WebP")
            .to_rgba8();
        assert!(
            u64::from(over_64_decoded.width()) * u64::from(over_64_decoded.height()) * 4
                <= MAX_WEBP_RGBA_BYTES as u64
        );
    }

    #[test]
    fn encode_rgba_to_webp_and_png_and_budget_guard() {
        let rgba = sample_rgba(16, 12);
        let (webp, png) = encode_rgba_to_webp_and_png(16, 12, &rgba).expect("encode webp + png");
        assert!(is_valid_webp(&webp));
        assert!(webp.len() <= MAX_FORMAT_BYTES);
        let png = png.expect("small PNG fallback fits within 32 MiB");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(png.len() <= MAX_FORMAT_BYTES);

        // Verify proportional downsampling step calculation when simulated WebP > 32 MiB.
        assert_eq!(
            next_downsampled_size_for_budget(4096, 4096, MAX_FORMAT_BYTES, MAX_FORMAT_BYTES),
            None
        );
        let (nw, nh) = next_downsampled_size_for_budget(4096, 4096, MAX_FORMAT_BYTES * 2, MAX_FORMAT_BYTES)
            .expect("oversized WebP must trigger downsample");
        assert!(nw < 4096 && nh < 4096 && nw >= 1 && nh >= 1);
        assert_eq!(next_downsampled_size_for_budget(1, 1, MAX_FORMAT_BYTES + 1, MAX_FORMAT_BYTES), None);
    }

    #[test]
    fn build_clipboard_offer_enforces_32mib_guard_and_roundtrips_via_memory_clipboard() {
        let rgba = sample_rgba(8, 6);
        let (webp, png) = encode_rgba_to_webp_and_png(8, 6, &rgba).expect("encode sample");
        let png = png.expect("png fallback");

        // Oversized WebP (> 32 MiB) must return an error instead of silently dropping.
        let mut oversized_webp = vec![0u8; MAX_FORMAT_BYTES + 1];
        oversized_webp[0..4].copy_from_slice(b"RIFF");
        oversized_webp[8..12].copy_from_slice(b"WEBP");
        assert!(build_clipboard_offer(Arc::from(oversized_webp), None).is_err());

        // Oversized PNG fallback (> 32 MiB) is omitted while valid WebP stays offered.
        let oversized_png = vec![0u8; MAX_FORMAT_BYTES + 1];
        let webp_only = build_clipboard_offer(
            Arc::from(webp.clone()),
            Some(Arc::from(oversized_png)),
        )
        .expect("oversized PNG omitted cleanly");
        assert!(webp_only.has_mime(MIME_WEBP));
        assert!(!webp_only.has_mime(MIME_PNG));

        // Round-trip via Rune's in-memory clipboard.
        let offer = build_clipboard_offer(Arc::from(webp.clone()), Some(Arc::from(png.clone())))
            .expect("build multi-format offer");
        let board = rune::clipboard::memory();
        board.set_offer(offer);

        let formats = board.available_formats();
        assert!(formats.iter().any(|f| f == MIME_WEBP), "formats: {formats:?}");
        assert!(formats.iter().any(|f| f == MIME_PNG), "formats: {formats:?}");
        #[cfg(target_os = "macos")]
        assert!(formats.iter().any(|f| f == UTI_WEBP), "formats: {formats:?}");

        assert_eq!(board.read_format(MIME_WEBP).as_deref(), Some(webp.as_slice()));
        assert_eq!(board.read_format(MIME_PNG).as_deref(), Some(png.as_slice()));
        #[cfg(target_os = "macos")]
        assert_eq!(board.read_format(UTI_WEBP).as_deref(), Some(webp.as_slice()));
    }

    #[test]
    fn suggested_webp_name_handles_images_pdfs_dotfiles_and_no_ext() {
        assert_eq!(suggested_webp_name("photo.jpg", None), "photo.webp");
        assert_eq!(suggested_webp_name("archive.tar.png", None), "archive.tar.webp");
        assert_eq!(suggested_webp_name("README", None), "README.webp");
        assert_eq!(suggested_webp_name(".hidden", None), ".hidden.webp");
        assert_eq!(suggested_webp_name(".hidden.png", None), ".hidden.webp");
        assert_eq!(suggested_webp_name("", None), "image.webp");
        assert_eq!(suggested_webp_name(".", None), "image.webp");

        assert_eq!(
            suggested_webp_name("report.pdf", Some(3)),
            format!("{}.webp", tr!("preview.webp_pdf_name", stem = "report", page = 3))
        );
        assert_eq!(
            suggested_webp_name("manual", Some(1)),
            format!("{}.webp", tr!("preview.webp_pdf_name", stem = "manual", page = 1))
        );
        assert_eq!(
            suggested_webp_name(".dotpdf.pdf", Some(2)),
            format!("{}.webp", tr!("preview.webp_pdf_name", stem = ".dotpdf", page = 2))
        );
    }

    #[test]
    fn write_webp_file_writes_atomically_and_rejects_invalid_bytes() {
        let dir = std::env::temp_dir().join(format!(
            "openexplorer-webp-test-{}-{}",
            std::process::id(),
            NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let out_path = dir.join("out.webp");
        assert!(write_webp_file(&out_path, b"not webp").is_err());
        assert!(!out_path.exists());

        let first = encode_rgba_to_webp(2, 2, &sample_rgba(2, 2)).expect("encode first");
        write_webp_file(&out_path, &first).expect("write first webp");
        assert_eq!(std::fs::read(&out_path).expect("read back"), first);

        let second = encode_rgba_to_webp(3, 2, &sample_rgba(3, 2)).expect("encode second");
        write_webp_file(&out_path, &second).expect("overwrite webp");
        assert_eq!(std::fs::read(&out_path).expect("read back overwritten"), second);

        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .expect("read temp dir")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp files must be cleaned up: {leftovers:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
