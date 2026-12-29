//! TIFF in the preview: checked against its pixel budget, then decoded through `image` and
//! handed to Rune as PNG (`rune-image` dropped its own TIFF support).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rune::{Image, ImageCache, ImageLimits};

pub(super) const TIFF_MAX_ALLOC: u64 = 256 << 20;

pub(super) fn map_tiff_error(err: image::ImageError) -> rune::ImageError {
    match err {
        image::ImageError::Limits(_) => rune::ImageError("TIFF image exceeds pixel budget".into()),
        other => rune::ImageError(other.to_string()),
    }
}

pub(crate) fn is_tiff_path(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff"))
}

pub(crate) fn is_tiff_bytes(bytes: &[u8]) -> bool {
    bytes.starts_with(b"II\x2A\0") || bytes.starts_with(b"MM\0\x2A") || bytes.starts_with(b"II\x2B\0") || bytes.starts_with(b"MM\0\x2B")
}

pub(super) fn valid_jpeg_chunk_dims((jw, jh): (u32, u32), chunk_w: u32, chunk_h: u32) -> bool {
    jw > 0
        && jh > 0
        && jw <= chunk_w
        && jh <= chunk_h
        && u64::from(jw).saturating_mul(u64::from(jh)).saturating_mul(4) <= TIFF_MAX_ALLOC
}

pub(super) fn validate_jpeg_chunk(data: &[u8], chunk_w: u32, chunk_h: u32) -> Result<(), rune::ImageError> {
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
pub(super) fn preflight_tiff(bytes: &[u8], max_source_side: u32, max_source_pixels: u64) -> Result<(), rune::ImageError> {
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

/// Encodes straight-alpha RGBA8 pixels for Rune's `ImageCache` without PNG DEFLATE overhead.
/// Uses an uncompressed 122-byte `BITMAPV4HEADER` top-down 32-bit `BI_BITFIELDS` BMP whose channel
/// masks match `[R, G, B, A]` verbatim (preserving `alpha == 0` under `BI_BITFIELDS`), falling back
/// to PNG when the raw BMP would exceed `max_encoded_bytes` or `u32` BMP limits.
pub(crate) fn encode_rgba_for_cache(w: u32, h: u32, raw: &[u8], max_encoded_bytes: usize) -> Result<Arc<[u8]>, rune::ImageError> {
    let expected = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4));
    if w > 0
        && h > 0
        && w <= i32::MAX as u32
        && h <= i32::MAX as u32
        && expected == Some(raw.len())
        && let Some(total) = 122usize
            .checked_add(raw.len())
            .filter(|&n| n <= max_encoded_bytes && n <= u32::MAX as usize)
    {
        let mut out = Vec::with_capacity(total);
        // BITMAPFILEHEADER (14 bytes)
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&122u32.to_le_bytes());
        // BITMAPV4HEADER (108 bytes)
        let mut dib = [0u8; 108];
        dib[0..4].copy_from_slice(&108u32.to_le_bytes());
        dib[4..8].copy_from_slice(&(w as i32).to_le_bytes());
        dib[8..12].copy_from_slice(&(-(h as i32)).to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&32u16.to_le_bytes());
        dib[16..20].copy_from_slice(&3u32.to_le_bytes()); // BI_BITFIELDS (keeps zero alpha)
        dib[20..24].copy_from_slice(&(raw.len() as u32).to_le_bytes());
        dib[40..44].copy_from_slice(&0x0000_00FFu32.to_le_bytes()); // R
        dib[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes()); // G
        dib[48..52].copy_from_slice(&0x00FF_0000u32.to_le_bytes()); // B
        dib[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes()); // A
        dib[56..60].copy_from_slice(&0x7352_4742u32.to_le_bytes()); // LCS_sRGB
        out.extend_from_slice(&dib);
        out.extend_from_slice(raw);
        return Ok(Arc::from(out));
    }
    let png = rune::encode_png_rgba8(w, h, raw)?;
    Ok(Arc::from(png))
}

fn decode_tiff_rgba(
    bytes: &[u8],
    max_source_side: u32,
    max_source_pixels: u64,
    target_max_side: Option<u32>,
) -> Result<(u32, u32, Vec<u8>), rune::ImageError> {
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
    Ok((w, h, raw))
}

#[cfg(test)]
pub(super) fn decode_tiff_to_png(
    bytes: &[u8],
    max_source_side: u32,
    max_source_pixels: u64,
    target_max_side: Option<u32>,
) -> Result<Arc<[u8]>, rune::ImageError> {
    let (w, h, raw) = decode_tiff_rgba(bytes, max_source_side, max_source_pixels, target_max_side)?;
    let png = rune::encode_png_rgba8(w, h, &raw)?;
    Ok(Arc::from(png))
}

pub(super) fn decode_tiff_for_cache(
    bytes: &[u8],
    max_source_side: u32,
    max_source_pixels: u64,
    target_max_side: Option<u32>,
    max_encoded_bytes: usize,
) -> Result<Arc<[u8]>, rune::ImageError> {
    let (w, h, raw) = decode_tiff_rgba(bytes, max_source_side, max_source_pixels, target_max_side)?;
    encode_rgba_for_cache(w, h, &raw, max_encoded_bytes)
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
    images.fetch_keyed_with_limits(key, limits, move |max_bytes| {
        decode_tiff_for_cache(&bytes, max_source_side, max_source_pixels, target_max_side, max_bytes)
    })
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
        decode_tiff_for_cache(&bytes, max_source_side, max_source_pixels, target_max_side, max_bytes)
    })
}
