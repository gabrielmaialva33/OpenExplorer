//! Off-UI-thread media container metadata probing for Properties and Quick Preview.
//!
//! Uses `rune::probe_media` first on local files (authoritative duration, upright display size,
//! frame rate, sound presence, and color gamut from Media Foundation on Windows or AVFoundation
//! on macOS), then enriches missing fields (codecs, audio sample rate/channels, and Linux /
//! Ogg / WebM / Matroska fallback) with bounded, panic-free container header parsing.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use openexplorer_i18n::{decimal, t, tr};
use rune::ColorGamut;

/// Maximum header bytes read from a file for container probing (`256 KiB`).
const HEAD_CAP: usize = 256 << 10;
/// Maximum `moov` box bytes read while walking an ISO BMFF (MP4/MOV/M4A) container (`2 MiB`).
const MOOV_CAP: usize = 2 << 20;
/// Maximum trailing bytes scanned to find the last `OggS` page granule position (`64 KiB`).
const OGG_TAIL_CAP: usize = 64 << 10;

/// Extracted video and audio metadata for Properties and Quick Preview.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaMetadata {
    pub duration: Option<f64>,
    pub resolution: Option<(u32, u32)>,
    pub fps: Option<f64>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_channels: Option<u16>,
    pub audio_sample_rate: Option<u32>,
    pub has_sound: Option<bool>,
    pub gamut: Option<ColorGamut>,
}

impl MediaMetadata {
    fn is_empty(&self) -> bool {
        self.duration.is_none()
            && self.resolution.is_none()
            && self.fps.is_none()
            && self.video_codec.is_none()
            && self.audio_codec.is_none()
            && self.audio_channels.is_none()
            && self.audio_sample_rate.is_none()
            && self.has_sound.is_none()
            && self.gamut.is_none()
    }

    fn merge_missing(&mut self, other: Self) {
        if self.duration.is_none() {
            self.duration = other.duration;
        }
        if self.resolution.is_none() {
            self.resolution = other.resolution;
        }
        if self.fps.is_none() {
            self.fps = other.fps;
        }
        if self.video_codec.is_none() {
            self.video_codec = other.video_codec;
        }
        if self.audio_codec.is_none() {
            self.audio_codec = other.audio_codec;
        }
        if self.audio_channels.is_none() {
            self.audio_channels = other.audio_channels;
        }
        if self.audio_sample_rate.is_none() {
            self.audio_sample_rate = other.audio_sample_rate;
        }
        if self.has_sound.is_none() {
            self.has_sound = other.has_sound;
        }
        if self.gamut.is_none() {
            self.gamut = other.gamut;
        }
    }

    /// Formats duration as `m:ss` (or `h:mm:ss` past an hour).
    pub fn format_duration(&self) -> Option<String> {
        let secs = self.duration.filter(|d| d.is_finite() && *d > 0.0)?;
        let total = secs.floor() as u64;
        let hours = total / 3600;
        let mins = (total % 3600) / 60;
        let rem = total % 60;
        Some(if hours > 0 { format!("{hours}:{mins:02}:{rem:02}") } else { format!("{mins}:{rem:02}") })
    }

    /// Formats pixel resolution as `W × H`.
    pub fn format_resolution(&self) -> Option<String> {
        let (w, h) = self.resolution.filter(|&(w, h)| w > 0 && h > 0)?;
        Some(format!("{w} × {h}"))
    }

    /// Formats frame rate localized with `media.fps_value`.
    pub fn format_fps(&self) -> Option<String> {
        let fps = self.fps.filter(|f| f.is_finite() && *f > 0.0 && *f <= 1000.0)?;
        let rounded = fps.round();
        let num = if (fps - rounded).abs() < 0.05 {
            format!("{rounded:.0}")
        } else {
            decimal(format!("{fps:.2}"))
        };
        Some(tr!("media.fps_value", fps = num))
    }

    /// Formats audio sample rate and channel count (e.g. `48 kHz · Stereo`).
    pub fn format_audio_format(&self) -> Option<String> {
        let mut parts = Vec::with_capacity(2);
        if let Some(rate) = self.audio_sample_rate.filter(|&r| r > 0) {
            parts.push(format_sample_rate(rate));
        }
        if let Some(ch) = self.audio_channels.filter(|&c| c > 0) {
            parts.push(format_channels(ch));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    /// Compact one-line summary for the Quick Preview footer pill or audio card.
    pub fn preview_summary(&self, is_audio: bool) -> Option<String> {
        let mut parts = Vec::with_capacity(6);
        if !is_audio {
            if let Some(res) = self.format_resolution() {
                parts.push(res);
            }
            if let Some(fps) = self.format_fps() {
                parts.push(fps);
            }
            if let Some(vc) = &self.video_codec {
                parts.push(vc.clone());
            }
            if let Some(ac) = &self.audio_codec {
                parts.push(ac.clone());
            }
            if let Some(rate) = self.audio_sample_rate.filter(|&r| r > 0) {
                parts.push(format_sample_rate(rate));
            }
            if self.gamut == Some(ColorGamut::DisplayP3) {
                parts.push("Display P3".into());
            }
        } else {
            if let Some(ac) = &self.audio_codec {
                parts.push(ac.clone());
            }
            if let Some(af) = self.format_audio_format() {
                parts.push(af);
            }
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    /// Concise summary for Properties › General tab (includes duration).
    pub fn properties_summary(&self) -> Option<String> {
        let mut parts = Vec::with_capacity(4);
        if let Some(dur) = self.format_duration() {
            parts.push(dur);
        }
        if let Some(res) = self.format_resolution() {
            parts.push(res);
        }
        if let Some(vc) = &self.video_codec {
            parts.push(vc.clone());
        } else if let Some(ac) = &self.audio_codec {
            parts.push(ac.clone());
        }
        if parts.is_empty()
            && let Some(af) = self.format_audio_format()
        {
            parts.push(af);
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

fn format_sample_rate(rate: u32) -> String {
    if rate >= 1000 {
        let khz = f64::from(rate) / 1000.0;
        let rounded = khz.round();
        if (khz - rounded).abs() < 0.005 {
            format!("{rounded:.0} kHz")
        } else if ((khz * 10.0) - (khz * 10.0).round()).abs() < 0.05 {
            format!("{} kHz", decimal(format!("{khz:.1}")))
        } else {
            format!("{} kHz", decimal(format!("{khz:.2}")))
        }
    } else {
        format!("{rate} Hz")
    }
}

fn format_channels(ch: u16) -> String {
    match ch {
        1 => t!("media.mono").into(),
        2 => t!("media.stereo").into(),
        6 => "5.1".into(),
        8 => "7.1".into(),
        n => tr!("media.channels_count", count = n),
    }
}

/// Probes a local media file strictly off the UI thread.
pub fn probe_local(path: &Path) -> Option<MediaMetadata> {
    if !std::fs::metadata(path).ok().is_some_and(|m| m.is_file()) {
        return None;
    }
    let mut out = MediaMetadata::default();
    if let Ok(info) = rune::probe_media(path) {
        out.duration = info.duration.filter(|d| d.is_finite() && *d > 0.0);
        out.resolution = info.natural_size.filter(|&(w, h)| w > 0 && h > 0);
        out.fps = info.frame_duration.filter(|d| d.is_finite() && *d > 0.0).map(|d| 1.0 / d);
        out.has_sound = Some(info.has_sound);
        out.gamut = (info.natural_size.is_some()).then_some(info.gamut);
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if let Some(parsed) = probe_local_headers(path, &ext) {
        out.merge_missing(parsed);
    }
    (!out.is_empty()).then_some(out)
}

/// Probes in-memory media bytes (for buffered remote files).
pub fn probe_bytes(bytes: &[u8], ext: &str) -> Option<MediaMetadata> {
    let file_len = bytes.len() as u64;
    let head = &bytes[..bytes.len().min(HEAD_CAP)];
    let mut out = parse_container_head(head, file_len, ext).unwrap_or_default();
    if is_mp4_head(head)
        && let Some(moov) = find_moov_in_slice(bytes)
    {
        let mut parsed = MediaMetadata::default();
        parse_moov(moov, &mut parsed);
        out.merge_missing(parsed);
    }
    if head.starts_with(b"OggS") && out.duration.is_none()
        && let Some(rate) = out.audio_sample_rate
    {
        let tail_start = bytes.len().saturating_sub(OGG_TAIL_CAP);
        out.duration = ogg_duration_from_tail(&bytes[tail_start..], rate);
    }
    (!out.is_empty()).then_some(out)
}

fn probe_local_headers(path: &Path, ext: &str) -> Option<MediaMetadata> {
    let mut file = File::open(path).ok()?;
    let file_len = file.metadata().ok().filter(|m| m.is_file())?.len();
    let head = read_bounded(&mut file, HEAD_CAP)?;
    let mut out = parse_container_head(&head, file_len, ext).unwrap_or_default();
    if is_mp4_head(&head)
        && let Some(moov) = read_mp4_moov(&mut file, file_len)
    {
        let mut parsed = MediaMetadata::default();
        parse_moov(&moov, &mut parsed);
        out.merge_missing(parsed);
    }
    if head.starts_with(b"OggS") && out.duration.is_none()
        && let Some(rate) = out.audio_sample_rate
        && file_len > 0
    {
        let seek_to = file_len.saturating_sub(OGG_TAIL_CAP as u64);
        if file.seek(SeekFrom::Start(seek_to)).is_ok()
            && let Some(tail) = read_bounded(&mut file, OGG_TAIL_CAP)
        {
            out.duration = ogg_duration_from_tail(&tail, rate);
        }
    }
    (!out.is_empty()).then_some(out)
}

fn read_bounded(file: &mut File, cap: usize) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; cap];
    let mut filled = 0usize;
    while filled < cap {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    buf.truncate(filled);
    Some(buf)
}

fn parse_container_head(head: &[u8], file_len: u64, ext: &str) -> Option<MediaMetadata> {
    if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WAVE" {
        return parse_wav(head, file_len);
    }
    if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"AVI " {
        return parse_avi(head);
    }
    if head.starts_with(b"fLaC") {
        return parse_flac(head);
    }
    if head.starts_with(b"OggS") {
        return parse_ogg_head(head);
    }
    if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return parse_ebml(head);
    }
    if is_mp4_head(head) {
        return None;
    }
    if head.starts_with(b"ID3") || matches!(ext, "mp3" | "mp2" | "mp1") {
        return parse_mp3(head, file_len);
    }
    if matches!(ext, "aac" | "adts") || is_adts_header(head) {
        return parse_adts(head);
    }
    None
}

fn is_mp4_head(head: &[u8]) -> bool {
    head.len() >= 12 && &head[4..8] == b"ftyp"
}

fn u16_le(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn u32_le(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn u16_be(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off.checked_add(2)?)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

fn u32_be(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn u64_be(b: &[u8], off: usize) -> Option<u64> {
    let s = b.get(off..off.checked_add(8)?)?;
    Some(u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
}

fn audio_format_tag_name(tag: u16) -> Option<&'static str> {
    match tag {
        0x0001 | 0xFFFE => Some("PCM"),
        0x0003 => Some("IEEE Float"),
        0x0055 => Some("MP3"),
        0x00FF => Some("AAC"),
        0x0160..=0x0163 => Some("WMA"),
        0x2000 => Some("AC-3"),
        0x2001 => Some("DTS"),
        0x674F..=0x6771 => Some("Vorbis"),
        0xF1AC => Some("FLAC"),
        _ => None,
    }
}

fn parse_wav(b: &[u8], file_len: u64) -> Option<MediaMetadata> {
    let mut off = 12usize;
    let mut out = MediaMetadata::default();
    let mut byte_rate = 0u32;
    let mut data_len: Option<u64> = None;
    while let Some(id) = b.get(off..off + 4) {
        let Some(size) = u32_le(b, off + 4) else { break };
        let payload_start = off.checked_add(8)?;
        if id == b"fmt " {
            let tag = u16_le(b, payload_start)?;
            let ch = u16_le(b, payload_start + 2)?;
            let sr = u32_le(b, payload_start + 4)?;
            byte_rate = u32_le(b, payload_start + 8).unwrap_or(0);
            out.audio_codec = audio_format_tag_name(tag).map(str::to_string);
            out.audio_channels = (ch > 0 && ch <= 32).then_some(ch);
            out.audio_sample_rate = (sr >= 4000).then_some(sr);
            out.has_sound = Some(true);
        } else if id == b"data" {
            let declared = u64::from(size);
            let avail = file_len.saturating_sub(payload_start as u64);
            data_len = Some(if declared == u64::from(u32::MAX) || declared > avail { avail } else { declared });
            break;
        }
        let step = (size as usize).checked_add(size as usize & 1)?;
        off = payload_start.checked_add(step)?;
    }
    if byte_rate > 0
        && let Some(len) = data_len
        && len > 0
    {
        out.duration = Some(len as f64 / f64::from(byte_rate));
    }
    (!out.is_empty()).then_some(out)
}

fn parse_flac(b: &[u8]) -> Option<MediaMetadata> {
    if b.len() < 42 || !b.starts_with(b"fLaC") {
        return None;
    }
    let btype = b[4] & 0x7F;
    let len = ((b[5] as usize) << 16) | ((b[6] as usize) << 8) | (b[7] as usize);
    if btype != 0 || len < 18 || 8 + len > b.len() {
        return None;
    }
    let info = &b[8..26];
    let sr = ((u32::from(info[10])) << 12) | ((u32::from(info[11])) << 4) | (u32::from(info[12]) >> 4);
    let ch = u16::from((info[12] >> 1) & 0x07) + 1;
    let total_samples = ((u64::from(info[13] & 0x0F)) << 32)
        | (u64::from(info[14]) << 24)
        | (u64::from(info[15]) << 16)
        | (u64::from(info[16]) << 8)
        | u64::from(info[17]);
    Some(MediaMetadata {
        duration: (sr > 0 && total_samples > 0).then(|| total_samples as f64 / f64::from(sr)),
        audio_codec: Some("FLAC".into()),
        audio_channels: Some(ch),
        audio_sample_rate: (sr > 0).then_some(sr),
        has_sound: Some(true),
        ..Default::default()
    })
}

fn parse_ogg_head(b: &[u8]) -> Option<MediaMetadata> {
    if b.len() < 28 || !b.starts_with(b"OggS") {
        return None;
    }
    let n_segs = usize::from(*b.get(26)?);
    let seg_end = 27usize.checked_add(n_segs)?;
    let segs = b.get(27..seg_end)?;
    let mut pkt_len = 0usize;
    for &s in segs {
        pkt_len = pkt_len.checked_add(usize::from(s))?;
        if s < 255 {
            break;
        }
    }
    let pkt = b.get(seg_end..seg_end.checked_add(pkt_len)?)?;
    if pkt.starts_with(b"OpusHead") && pkt.len() >= 19 {
        let ch = u16::from(pkt[9]);
        return Some(MediaMetadata {
            audio_codec: Some("Opus".into()),
            audio_channels: (ch > 0).then_some(ch),
            audio_sample_rate: Some(48_000),
            has_sound: Some(true),
            ..Default::default()
        });
    }
    if pkt.starts_with(b"\x01vorbis") && pkt.len() >= 16 {
        let ch = u16::from(pkt[11]);
        let sr = u32_le(pkt, 12)?;
        return Some(MediaMetadata {
            audio_codec: Some("Vorbis".into()),
            audio_channels: (ch > 0).then_some(ch),
            audio_sample_rate: (sr > 0).then_some(sr),
            has_sound: Some(true),
            ..Default::default()
        });
    }
    if pkt.starts_with(b"\x7fFLAC") && pkt.len() >= 31 {
        let sr = ((u32::from(pkt[27])) << 12) | ((u32::from(pkt[28])) << 4) | (u32::from(pkt[29]) >> 4);
        let ch = u16::from((pkt[29] >> 1) & 0x07) + 1;
        return Some(MediaMetadata {
            audio_codec: Some("FLAC".into()),
            audio_channels: Some(ch),
            audio_sample_rate: (sr > 0).then_some(sr),
            has_sound: Some(true),
            ..Default::default()
        });
    }
    None
}

fn ogg_duration_from_tail(tail: &[u8], sample_rate: u32) -> Option<f64> {
    if sample_rate == 0 || tail.len() < 14 {
        return None;
    }
    let mut best_granule: Option<u64> = None;
    let mut i = tail.len().saturating_sub(14);
    loop {
        if tail.get(i..i + 4) == Some(b"OggS")
            && tail.get(i + 4) == Some(&0)
            && tail.get(i + 5).is_some_and(|f| (f & 0x04) != 0)
            && let Some(raw) = tail.get(i + 6..i + 14)
        {
            let g = u64::from_le_bytes([raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7]]);
            if g != u64::MAX && g > 0 {
                best_granule = Some(g);
                break;
            }
        }
        if i == 0 {
            break;
        }
        i -= 1;
    }
    best_granule.map(|g| g as f64 / f64::from(sample_rate))
}

fn mp3_vbr_duration(b: &[u8], pos: usize, ver_bits: u8, layer_bits: u8, ch_mode: u8, rate: u32) -> Option<f64> {
    if rate == 0 {
        return None;
    }
    let side_info = match (ver_bits, ch_mode == 3) {
        (3, true) => 17,
        (3, false) => 32,
        (_, true) => 9,
        (_, false) => 17,
    };
    let samples_per_frame = match (ver_bits, layer_bits) {
        (_, 3) => 384.0,
        (3, _) => 1152.0,
        (_, 1) => 576.0,
        _ => 1152.0,
    };
    let xing = pos.checked_add(4 + side_info)?;
    if matches!(b.get(xing..xing + 4), Some(b"Xing" | b"Info"))
        && let Some(flags) = u32_be(b, xing + 4)
        && (flags & 0x01) != 0
        && let Some(frames) = u32_be(b, xing + 8)
        && frames > 0
    {
        return Some((f64::from(frames) * samples_per_frame) / f64::from(rate)).filter(|d| d.is_finite() && *d > 0.0);
    }
    if ver_bits == 3 && layer_bits == 1 {
        let vbri = pos.checked_add(4 + 32)?;
        if b.get(vbri..vbri + 4) == Some(b"VBRI")
            && let Some(frames) = u32_be(b, vbri + 14)
            && frames > 0
        {
            return Some((f64::from(frames) * 1152.0) / f64::from(rate)).filter(|d| d.is_finite() && *d > 0.0);
        }
    }
    None
}

fn parse_mp3(b: &[u8], _file_len: u64) -> Option<MediaMetadata> {
    let mut off = 0usize;
    if b.len() >= 10 && &b[..3] == b"ID3" {
        if (b[6] | b[7] | b[8] | b[9]) & 0x80 != 0 {
            return None;
        }
        let sz = ((b[6] as usize) << 21) | ((b[7] as usize) << 14) | ((b[8] as usize) << 7) | (b[9] as usize);
        let footer = if b[5] & 0x10 != 0 { 10 } else { 0 };
        off = 10usize.checked_add(sz)?.checked_add(footer)?;
    }
    if b.len() < 4 || off > b.len() - 4 {
        return None;
    }
    let scan_end = (b.len() - 4).min(off.saturating_add(16 << 10));
    let mut pos = off;
    while pos <= scan_end {
        if b[pos] == 0xFF && (b[pos + 1] & 0xE0) == 0xE0 {
            let ver_bits = (b[pos + 1] >> 3) & 0x03;
            let layer_bits = (b[pos + 1] >> 1) & 0x03;
            let br_idx = usize::from((b[pos + 2] >> 4) & 0x0F);
            let sr_idx = usize::from((b[pos + 2] >> 2) & 0x03);
            let ch_mode = (b[pos + 3] >> 6) & 0x03;
            if ver_bits != 1 && layer_bits != 0 && br_idx != 0 && br_idx != 15 && sr_idx < 3 {
                let rate = match ver_bits {
                    3 => [44_100, 48_000, 32_000][sr_idx],
                    2 => [22_050, 24_000, 16_000][sr_idx],
                    0 => [11_025, 12_000, 8_000][sr_idx],
                    _ => return None,
                };
                let codec = match layer_bits {
                    1 => "MP3",
                    2 => "MP2",
                    3 => "MP1",
                    _ => "MP3",
                };
                let ch = if ch_mode == 3 { 1u16 } else { 2u16 };
                let dur = mp3_vbr_duration(b, pos, ver_bits, layer_bits, ch_mode, rate);
                return Some(MediaMetadata {
                    duration: dur,
                    audio_codec: Some(codec.into()),
                    audio_channels: Some(ch),
                    audio_sample_rate: Some(rate),
                    has_sound: Some(true),
                    ..Default::default()
                });
            }
        }
        pos += 1;
    }
    None
}

fn is_adts_header(b: &[u8]) -> bool {
    b.len() >= 7 && b[0] == 0xFF && (b[1] & 0xF6) == 0xF0
}

fn parse_adts(b: &[u8]) -> Option<MediaMetadata> {
    if !is_adts_header(b) {
        return None;
    }
    const RATES: [u32; 13] = [
        96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000, 7_350,
    ];
    let sr_idx = usize::from((b[2] >> 2) & 0x0F);
    let sr = RATES.get(sr_idx).copied();
    let ch_cfg = u16::from(((b[2] & 0x01) << 2) | (b[3] >> 6));
    let ch = match ch_cfg {
        1..=6 => Some(ch_cfg),
        7 => Some(8),
        _ => None,
    };
    Some(MediaMetadata {
        audio_codec: Some("AAC".into()),
        audio_channels: ch,
        audio_sample_rate: sr,
        has_sound: Some(true),
        ..Default::default()
    })
}

fn find_moov_in_slice(bytes: &[u8]) -> Option<&[u8]> {
    let mut off = 0u64;
    let total = bytes.len() as u64;
    while off + 8 <= total {
        let off_u = off as usize;
        let size32 = u32_be(bytes, off_u)?;
        let kind = bytes.get(off_u + 4..off_u + 8)?;
        let (box_len, hdr_len) = match size32 {
            0 => (total - off, 8u64),
            1 => (u64_be(bytes, off_u + 8)?, 16u64),
            n => (u64::from(n), 8u64),
        };
        if box_len < hdr_len || off.checked_add(box_len)? > total {
            return None;
        }
        if kind == b"moov" {
            let start = (off + hdr_len) as usize;
            let end = (off + box_len).min(off + hdr_len + MOOV_CAP as u64) as usize;
            return bytes.get(start..end);
        }
        off += box_len;
    }
    None
}

fn read_mp4_moov(file: &mut File, file_len: u64) -> Option<Vec<u8>> {
    let mut off = 0u64;
    let mut hdr = [0u8; 16];
    let mut hops = 0usize;
    while off + 8 <= file_len && hops < 256 {
        hops += 1;
        file.seek(SeekFrom::Start(off)).ok()?;
        let read = file.read(&mut hdr[..8]).ok()?;
        if read < 8 {
            return None;
        }
        let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let kind = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let (box_len, hdr_len) = match size32 {
            0 => (file_len - off, 8u64),
            1 => {
                if file.read(&mut hdr[8..16]).ok()? < 8 {
                    return None;
                }
                (u64::from_be_bytes(hdr[8..16].try_into().ok()?), 16u64)
            }
            n => (u64::from(n), 8u64),
        };
        if box_len < hdr_len || off.checked_add(box_len)? > file_len {
            return None;
        }
        if &kind == b"moov" {
            let payload_len = box_len - hdr_len;
            if payload_len > MOOV_CAP as u64 {
                return None;
            }
            file.seek(SeekFrom::Start(off + hdr_len)).ok()?;
            return read_bounded(file, payload_len as usize);
        }
        off += box_len;
    }
    None
}

fn iter_mp4_boxes(buf: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut off = 0usize;
    std::iter::from_fn(move || {
        if off + 8 > buf.len() {
            return None;
        }
        let size32 = u32_be(buf, off)?;
        let kind = buf.get(off + 4..off + 8)?;
        let (box_len, hdr_len) = match size32 {
            0 => (buf.len() - off, 8usize),
            1 => {
                let len64 = usize::try_from(u64_be(buf, off + 8)?).ok()?;
                (len64, 16usize)
            }
            n => (n as usize, 8usize),
        };
        if box_len < hdr_len || off.checked_add(box_len)? > buf.len() {
            return None;
        }
        let payload = &buf[off + hdr_len..off + box_len];
        off += box_len;
        Some((kind, payload))
    })
}

fn parse_moov(moov: &[u8], out: &mut MediaMetadata) {
    for (kind, payload) in iter_mp4_boxes(moov) {
        if kind == b"mvhd" && out.duration.is_none() {
            out.duration = parse_mvhd_duration(payload);
        } else if kind == b"trak" {
            parse_trak(payload, out);
        }
    }
}

fn parse_mvhd_duration(b: &[u8]) -> Option<f64> {
    let ver = *b.first()?;
    let (scale, dur) = if ver == 1 {
        (u32_be(b, 20)?, u64_be(b, 24)?)
    } else {
        (u32_be(b, 12)?, u64::from(u32_be(b, 16)?))
    };
    (scale > 0 && dur > 0).then(|| dur as f64 / f64::from(scale))
}

fn parse_trak(trak: &[u8], out: &mut MediaMetadata) {
    for (kind, payload) in iter_mp4_boxes(trak) {
        if kind == b"mdia" {
            parse_mdia(payload, out);
        }
    }
}

fn parse_mdia(mdia: &[u8], out: &mut MediaMetadata) {
    let mut handler: Option<[u8; 4]> = None;
    let mut timescale = 0u32;
    let mut mdia_dur = 0u64;
    let mut minf: Option<&[u8]> = None;
    for (kind, payload) in iter_mp4_boxes(mdia) {
        match kind {
            b"hdlr" if payload.len() >= 12 => {
                handler = payload[8..12].try_into().ok();
            }
            b"mdhd" => {
                if let Some((ts, dur)) = parse_mdhd(payload) {
                    timescale = ts;
                    mdia_dur = dur;
                }
            }
            b"minf" => minf = Some(payload),
            _ => {}
        }
    }
    let Some(minf) = minf else { return };
    for (kind, stbl) in iter_mp4_boxes(minf) {
        if kind != b"stbl" {
            continue;
        }
        let mut stts_fps: Option<f64> = None;
        for (sk, sp) in iter_mp4_boxes(stbl) {
            match sk {
                b"stsd" => match handler.as_ref() {
                    Some(b"vide") => parse_video_stsd(sp, out),
                    Some(b"soun") => parse_audio_stsd(sp, out),
                    _ => {}
                },
                b"stts" if handler.as_ref() == Some(b"vide") => {
                    stts_fps = parse_stts_fps(sp, timescale);
                }
                _ => {}
            }
        }
        if handler.as_ref() == Some(b"vide") && out.fps.is_none() {
            out.fps = stts_fps;
        }
    }
    if out.duration.is_none() && timescale > 0 && mdia_dur > 0 {
        out.duration = Some(mdia_dur as f64 / f64::from(timescale));
    }
}

fn parse_mdhd(b: &[u8]) -> Option<(u32, u64)> {
    let ver = *b.first()?;
    if ver == 1 {
        Some((u32_be(b, 20)?, u64_be(b, 24)?))
    } else {
        Some((u32_be(b, 12)?, u64::from(u32_be(b, 16)?)))
    }
}

fn parse_stts_fps(stts: &[u8], timescale: u32) -> Option<f64> {
    if timescale == 0 || stts.len() < 16 {
        return None;
    }
    let count = u32_be(stts, 4)? as usize;
    let (mut total_samples, mut total_delta) = (0u64, 0u64);
    for i in 0..count.min(256) {
        let off = 8 + i * 8;
        let Some(sc) = u32_be(stts, off) else { break };
        let Some(sd) = u32_be(stts, off + 4) else { break };
        total_samples = total_samples.saturating_add(u64::from(sc));
        total_delta = total_delta.saturating_add(u64::from(sc).saturating_mul(u64::from(sd)));
    }
    (total_samples > 0 && total_delta > 0)
        .then(|| (total_samples as f64 * f64::from(timescale)) / total_delta as f64)
}

/// Strips control and Unicode bidi override characters, trims, and caps length for untrusted
/// codec/FourCC strings extracted from container headers.
fn sanitize_codec_label(raw: &str) -> Option<String> {
    const MAX_LEN: usize = 32;
    let cleaned: String = raw
        .chars()
        .filter(|&c| {
            !c.is_control()
                && !matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}')
        })
        .take(MAX_LEN)
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn mp4_video_codec(fourcc: &[u8]) -> Option<String> {
    Some(match fourcc {
        b"avc1" | b"avc3" => "H.264",
        b"hvc1" | b"hev1" => "HEVC",
        b"av01" => "AV1",
        b"vp09" => "VP9",
        b"vp08" => "VP8",
        b"mp4v" => "MPEG-4",
        b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" | b"ap4x" => "ProRes",
        b"mjpa" | b"mjpb" => "MJPEG",
        b"dvh1" | b"dvhe" => "Dolby Vision",
        _ => return std::str::from_utf8(fourcc).ok().and_then(sanitize_codec_label),
    }
    .into())
}

fn mp4_audio_codec(fourcc: &[u8]) -> Option<String> {
    Some(match fourcc {
        b"mp4a" => "AAC",
        b"Opus" => "Opus",
        b"fLaC" => "FLAC",
        b"alac" => "ALAC",
        b"ac-3" => "AC-3",
        b"ec-3" => "E-AC-3",
        b"lpcm" | b"sowt" | b"twos" | b"in24" | b"in32" | b"fl32" | b"fl64" => "PCM",
        b".mp3" => "MP3",
        _ => return std::str::from_utf8(fourcc).ok().and_then(sanitize_codec_label),
    }
    .into())
}

fn parse_video_stsd(stsd: &[u8], out: &mut MediaMetadata) {
    // FullBox header (8) + VisualSampleEntry: size/type (8) + reserved/idx (8) + predef/res (16) + width (2) + height (2) = 44 bytes.
    if stsd.len() < 44 {
        return;
    }
    let entry_len = u32_be(stsd, 8).unwrap_or(0) as usize;
    if entry_len < 36 || 8 + entry_len > stsd.len() {
        return;
    }
    if out.video_codec.is_none() {
        out.video_codec = mp4_video_codec(&stsd[12..16]);
    }
    if out.resolution.is_none()
        && let (Some(w), Some(h)) = (u16_be(stsd, 40), u16_be(stsd, 42))
        && w > 0
        && h > 0
    {
        out.resolution = Some((u32::from(w), u32::from(h)));
    }
}

fn parse_audio_stsd(stsd: &[u8], out: &mut MediaMetadata) {
    // FullBox header (8) + AudioSampleEntry: size/type (8) + reserved/idx (8) + ver/rev/vendor (8) + ch (2) + ... + sr (4 at 40..44).
    if stsd.len() < 44 {
        return;
    }
    let entry_len = u32_be(stsd, 8).unwrap_or(0) as usize;
    if entry_len < 36 || 8 + entry_len > stsd.len() {
        return;
    }
    out.has_sound = Some(true);
    if out.audio_codec.is_none() {
        out.audio_codec = mp4_audio_codec(&stsd[12..16]);
    }
    if out.audio_channels.is_none()
        && let Some(ch) = u16_be(stsd, 32)
        && ch > 0
        && ch <= 32
    {
        out.audio_channels = Some(ch);
    }
    if out.audio_sample_rate.is_none()
        && let Some(sr_fixed) = u32_be(stsd, 40)
    {
        let sr = sr_fixed >> 16;
        if sr >= 4000 {
            out.audio_sample_rate = Some(sr);
        }
    }
}

fn read_ebml_id(b: &[u8], off: usize) -> Option<(u64, usize)> {
    let first = *b.get(off)?;
    let len = first.leading_zeros() as usize + 1;
    if len == 0 || len > 4 || off + len > b.len() {
        return None;
    }
    let mut val = u64::from(first);
    for &byte in &b[off + 1..off + len] {
        val = (val << 8) | u64::from(byte);
    }
    Some((val, len))
}

fn read_ebml_vint(b: &[u8], off: usize) -> Option<(Option<u64>, usize)> {
    let first = *b.get(off)?;
    let len = first.leading_zeros() as usize + 1;
    if len == 0 || len > 8 || off + len > b.len() {
        return None;
    }
    let mask = 0xFFu8.checked_shr(len as u32).unwrap_or(0);
    let mut val = u64::from(first & mask);
    let mut all_ones = (first & mask) == mask;
    for &byte in &b[off + 1..off + len] {
        val = (val << 8) | u64::from(byte);
        all_ones &= byte == 0xFF;
    }
    Some(((!all_ones).then_some(val), len))
}

fn ebml_uint(b: &[u8]) -> Option<u64> {
    if b.is_empty() || b.len() > 8 {
        return None;
    }
    let mut v = 0u64;
    for &byte in b {
        v = (v << 8) | u64::from(byte);
    }
    Some(v)
}

fn ebml_float(b: &[u8]) -> Option<f64> {
    match b.len() {
        4 => Some(f64::from(f32::from_be_bytes(b.try_into().ok()?))),
        8 => Some(f64::from_be_bytes(b.try_into().ok()?)),
        _ => None,
    }
}

fn ebml_codec_name(id: &str) -> String {
    match id {
        "V_VP8" => "VP8",
        "V_VP9" => "VP9",
        "V_AV1" => "AV1",
        "V_MPEG4/ISO/AVC" => "H.264",
        "V_MPEGH/ISO/HEVC" => "HEVC",
        "A_OPUS" => "Opus",
        "A_VORBIS" => "Vorbis",
        "A_AAC" => "AAC",
        "A_FLAC" => "FLAC",
        "A_MPEG/L3" => "MP3",
        "A_AC3" => "AC-3",
        "A_EAC3" => "E-AC-3",
        "A_PCM/INT/LIT" | "A_PCM/INT/BIG" | "A_PCM/FLOAT/IEEE" => "PCM",
        other => return sanitize_codec_label(other).unwrap_or_default(),
    }
    .into()
}

fn parse_ebml(b: &[u8]) -> Option<MediaMetadata> {
    let mut out = MediaMetadata::default();
    let mut ts_scale = 1_000_000.0f64;
    let mut raw_dur: Option<f64> = None;
    let mut off = 0usize;
    // Walk top-level EBML header + Segment children.
    while off < b.len() {
        let Some((id, id_len)) = read_ebml_id(b, off) else { break };
        let Some((size_opt, sz_len)) = read_ebml_vint(b, off + id_len) else { break };
        let payload_start = off + id_len + sz_len;
        if id == 0x1853_8067 {
            // Segment: descend straight into children.
            off = payload_start;
            continue;
        }
        if id == 0x1F43_B675 {
            break; // Cluster: header metadata done.
        }
        let Some(size) = size_opt.and_then(|s| usize::try_from(s).ok()) else { break };
        let Some(payload_end) = payload_start.checked_add(size).map(|e| e.min(b.len())) else { break };
        let payload = &b[payload_start..payload_end];
        match id {
            0x1549_A966 => parse_ebml_info(payload, &mut ts_scale, &mut raw_dur),
            0x1654_AE6B => parse_ebml_tracks(payload, &mut out),
            _ => {}
        }
        if payload_end <= off {
            break;
        }
        off = payload_end;
    }
    if let Some(d) = raw_dur.filter(|d| d.is_finite() && *d > 0.0) {
        out.duration = Some((d * ts_scale) / 1_000_000_000.0).filter(|x| x.is_finite() && *x > 0.0);
    }
    (!out.is_empty()).then_some(out)
}

fn parse_ebml_info(b: &[u8], ts_scale: &mut f64, raw_dur: &mut Option<f64>) {
    let mut off = 0usize;
    while off < b.len() {
        let Some((id, id_len)) = read_ebml_id(b, off) else { break };
        let Some((Some(sz), sz_len)) = read_ebml_vint(b, off + id_len) else { break };
        let ps = off + id_len + sz_len;
        let Some(pe) = usize::try_from(sz).ok().and_then(|s| ps.checked_add(s)).filter(|&e| e <= b.len()) else { break };
        let p = &b[ps..pe];
        match id {
            0x2A_D7B1 => {
                if let Some(v) = ebml_uint(p).filter(|&v| v > 0) {
                    *ts_scale = v as f64;
                }
            }
            0x4489 => *raw_dur = ebml_float(p),
            _ => {}
        }
        off = pe;
    }
}

fn parse_ebml_tracks(b: &[u8], out: &mut MediaMetadata) {
    let mut off = 0usize;
    while off < b.len() {
        let Some((id, id_len)) = read_ebml_id(b, off) else { break };
        let Some((Some(sz), sz_len)) = read_ebml_vint(b, off + id_len) else { break };
        let ps = off + id_len + sz_len;
        let Some(pe) = usize::try_from(sz).ok().and_then(|s| ps.checked_add(s)).filter(|&e| e <= b.len()) else { break };
        if id == 0xAE {
            parse_ebml_track_entry(&b[ps..pe], out);
        }
        off = pe;
    }
}

fn parse_ebml_track_entry(b: &[u8], out: &mut MediaMetadata) {
    let mut track_type = 0u64;
    let mut codec_id: Option<String> = None;
    let mut default_dur: Option<u64> = None;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut sr: Option<u32> = None;
    let mut ch: Option<u16> = None;
    let mut off = 0usize;
    while off < b.len() {
        let Some((id, id_len)) = read_ebml_id(b, off) else { break };
        let Some((Some(sz), sz_len)) = read_ebml_vint(b, off + id_len) else { break };
        let ps = off + id_len + sz_len;
        let Some(pe) = usize::try_from(sz).ok().and_then(|s| ps.checked_add(s)).filter(|&e| e <= b.len()) else { break };
        let p = &b[ps..pe];
        match id {
            0x83 => track_type = ebml_uint(p).unwrap_or(0),
            0x86 => {
                codec_id = std::str::from_utf8(p)
                    .ok()
                    .map(ebml_codec_name)
                    .filter(|s| !s.is_empty());
            }
            0x23_E383 => default_dur = ebml_uint(p).filter(|&v| v > 0),
            0xE0 => parse_ebml_video(p, &mut width, &mut height),
            0xE1 => parse_ebml_audio(p, &mut sr, &mut ch),
            _ => {}
        }
        off = pe;
    }
    if track_type == 1 {
        if out.video_codec.is_none() {
            out.video_codec = codec_id;
        }
        if out.resolution.is_none() && width > 0 && height > 0 {
            out.resolution = Some((width, height));
        }
        if out.fps.is_none()
            && let Some(ns) = default_dur
        {
            out.fps = Some(1_000_000_000.0 / ns as f64);
        }
    } else if track_type == 2 {
        out.has_sound = Some(true);
        if out.audio_codec.is_none() {
            out.audio_codec = codec_id;
        }
        if out.audio_sample_rate.is_none() {
            out.audio_sample_rate = sr;
        }
        if out.audio_channels.is_none() {
            out.audio_channels = ch;
        }
    }
}

fn parse_ebml_video(b: &[u8], width: &mut u32, height: &mut u32) {
    let mut off = 0usize;
    while off < b.len() {
        let Some((id, id_len)) = read_ebml_id(b, off) else { break };
        let Some((Some(sz), sz_len)) = read_ebml_vint(b, off + id_len) else { break };
        let ps = off + id_len + sz_len;
        let Some(pe) = usize::try_from(sz).ok().and_then(|s| ps.checked_add(s)).filter(|&e| e <= b.len()) else { break };
        let p = &b[ps..pe];
        match id {
            0xB0 => *width = ebml_uint(p).unwrap_or(0) as u32,
            0xBA => *height = ebml_uint(p).unwrap_or(0) as u32,
            _ => {}
        }
        off = pe;
    }
}

fn parse_ebml_audio(b: &[u8], sr: &mut Option<u32>, ch: &mut Option<u16>) {
    let mut off = 0usize;
    while off < b.len() {
        let Some((id, id_len)) = read_ebml_id(b, off) else { break };
        let Some((Some(sz), sz_len)) = read_ebml_vint(b, off + id_len) else { break };
        let ps = off + id_len + sz_len;
        let Some(pe) = usize::try_from(sz).ok().and_then(|s| ps.checked_add(s)).filter(|&e| e <= b.len()) else { break };
        let p = &b[ps..pe];
        match id {
            0xB5 => {
                *sr = ebml_float(p).filter(|f| f.is_finite() && *f > 0.0).map(|f| f.round() as u32);
            }
            0x9F => {
                *ch = ebml_uint(p).filter(|&v| v > 0 && v <= 32).map(|v| v as u16);
            }
            _ => {}
        }
        off = pe;
    }
}

fn parse_avi(b: &[u8]) -> Option<MediaMetadata> {
    let mut out = MediaMetadata::default();
    let mut off = 12usize;
    while off + 8 <= b.len() {
        let id = &b[off..off + 4];
        let Some(size) = u32_le(b, off + 4) else { break };
        let ps = off + 8;
        let Some(pe) = ps.checked_add(size as usize).map(|e| e.min(b.len())) else { break };
        if id == b"LIST" && ps + 4 <= pe && &b[ps..ps + 4] == b"hdrl" {
            parse_avi_hdrl(&b[ps + 4..pe], &mut out);
            break;
        }
        let step = (size as usize).checked_add(size as usize & 1)?;
        off = ps.checked_add(step)?;
    }
    (!out.is_empty()).then_some(out)
}

fn parse_avi_hdrl(b: &[u8], out: &mut MediaMetadata) {
    let mut off = 0usize;
    while off + 8 <= b.len() {
        let id = &b[off..off + 4];
        let Some(size) = u32_le(b, off + 4) else { break };
        let ps = off + 8;
        let Some(pe) = ps.checked_add(size as usize).map(|e| e.min(b.len())) else { break };
        if id == b"avih" && pe - ps >= 40 {
            let us_per_frame = u32_le(b, ps).unwrap_or(0);
            let frames = u32_le(b, ps + 16).unwrap_or(0);
            let w = u32_le(b, ps + 32).unwrap_or(0);
            let h = u32_le(b, ps + 36).unwrap_or(0);
            if us_per_frame > 0 {
                out.fps = Some(1_000_000.0 / f64::from(us_per_frame));
                if frames > 0 {
                    out.duration = Some((f64::from(frames) * f64::from(us_per_frame)) / 1_000_000.0);
                }
            }
            if w > 0 && h > 0 {
                out.resolution = Some((w, h));
            }
        } else if id == b"LIST" && ps + 4 <= pe && &b[ps..ps + 4] == b"strl" {
            parse_avi_strl(&b[ps + 4..pe], out);
        }
        let Some(step) = (size as usize).checked_add(size as usize & 1) else { break };
        let Some(next) = ps.checked_add(step) else { break };
        off = next;
    }
}

fn parse_avi_strl(b: &[u8], out: &mut MediaMetadata) {
    let mut stream_type: Option<[u8; 4]> = None;
    let mut off = 0usize;
    while off + 8 <= b.len() {
        let id = &b[off..off + 4];
        let Some(size) = u32_le(b, off + 4) else { break };
        let ps = off + 8;
        let Some(pe) = ps.checked_add(size as usize).map(|e| e.min(b.len())) else { break };
        if id == b"strh" && pe - ps >= 8 {
            stream_type = b[ps..ps + 4].try_into().ok();
            if stream_type.as_ref() == Some(b"vids") && out.video_codec.is_none() {
                let hdl = &b[ps + 4..ps + 8];
                if let Ok(s) = std::str::from_utf8(hdl)
                    && let Some(t) = sanitize_codec_label(s)
                {
                    out.video_codec = Some(t.to_ascii_uppercase());
                }
            }
        } else if id == b"strf" && stream_type.as_ref() == Some(b"auds") && pe - ps >= 16 {
            out.has_sound = Some(true);
            let tag = u16_le(b, ps).unwrap_or(0);
            let ch = u16_le(b, ps + 2).unwrap_or(0);
            let sr = u32_le(b, ps + 4).unwrap_or(0);
            if out.audio_codec.is_none() {
                out.audio_codec = audio_format_tag_name(tag).map(str::to_string);
            }
            if out.audio_channels.is_none() && ch > 0 {
                out.audio_channels = Some(ch);
            }
            if out.audio_sample_rate.is_none() && sr >= 4000 {
                out.audio_sample_rate = Some(sr);
            }
        }
        let Some(step) = (size as usize).checked_add(size as usize & 1) else { break };
        let Some(next) = ps.checked_add(step) else { break };
        off = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_real_clip_mp4_and_generated_wav() {
        let dir = std::env::temp_dir().join(format!("oe-media-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mp4 = dir.join("clip.mp4");
        let clip_bytes = include_bytes!("../tests/data/clip.mp4");
        std::fs::write(&mp4, clip_bytes).unwrap();
        let meta = probe_local(&mp4).expect("clip.mp4 must probe");
        assert!(meta.duration.is_some_and(|d| d > 0.5), "duration: {meta:?}");
        assert_eq!(meta.resolution, Some((320, 180)), "resolution: {meta:?}");
        assert!(meta.fps.is_some_and(|f| f > 1.0), "fps: {meta:?}");
        assert_eq!(meta.video_codec.as_deref(), Some("H.264"));
        assert_eq!(meta.audio_codec.as_deref(), Some("AAC"));
        assert_eq!(meta.audio_channels, Some(1));
        assert_eq!(meta.audio_sample_rate, Some(44_100));
        assert!(meta.preview_summary(false).is_some());
        assert!(meta.properties_summary().is_some());

        // Header-only byte probe must extract resolution & audio format from MP4 `stsd` boxes directly.
        let bmeta = probe_bytes(clip_bytes, "mp4").expect("clip.mp4 bytes must probe");
        assert_eq!(bmeta.resolution, Some((320, 180)), "byte resolution: {bmeta:?}");
        assert_eq!(bmeta.video_codec.as_deref(), Some("H.264"));
        assert_eq!(bmeta.audio_codec.as_deref(), Some("AAC"));
        assert_eq!(bmeta.audio_channels, Some(1));
        assert_eq!(bmeta.audio_sample_rate, Some(44_100));

        let wav = dir.join("tone.wav");
        std::fs::write(&wav, crate::tone_wav(1)).unwrap();
        let ameta = probe_local(&wav).expect("tone.wav must probe");
        assert!(ameta.duration.is_some_and(|d| (d - 1.0).abs() < 0.2), "duration: {ameta:?}");
        assert_eq!(ameta.audio_codec.as_deref(), Some("PCM"));
        assert_eq!(ameta.audio_channels, Some(1));
        assert_eq!(ameta.audio_sample_rate, Some(22_050));
        assert_eq!(ameta.has_sound, Some(true));
        let summary = ameta.preview_summary(true).unwrap();
        assert!(summary.contains("PCM") && summary.contains("kHz"), "{summary}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn probes_synthetic_ogg_opus_vorbis_flac_ebml_and_rejects_garbage() {
        // Ogg Opus BOS page.
        let mut ogg_opus = vec![0u8; 27 + 1 + 19];
        ogg_opus[..4].copy_from_slice(b"OggS");
        ogg_opus[26] = 1;
        ogg_opus[27] = 19;
        ogg_opus[28..36].copy_from_slice(b"OpusHead");
        ogg_opus[37] = 2; // stereo
        let m = probe_bytes(&ogg_opus, "opus").unwrap();
        assert_eq!(m.audio_codec.as_deref(), Some("Opus"));
        assert_eq!(m.audio_channels, Some(2));
        assert_eq!(m.audio_sample_rate, Some(48_000));

        // Ogg Vorbis BOS page.
        let mut ogg_vorbis = vec![0u8; 27 + 1 + 16];
        ogg_vorbis[..4].copy_from_slice(b"OggS");
        ogg_vorbis[26] = 1;
        ogg_vorbis[27] = 16;
        ogg_vorbis[28..35].copy_from_slice(b"\x01vorbis");
        ogg_vorbis[39] = 1; // mono
        ogg_vorbis[40..44].copy_from_slice(&44_100u32.to_le_bytes());
        let mv = probe_bytes(&ogg_vorbis, "ogg").unwrap();
        assert_eq!(mv.audio_codec.as_deref(), Some("Vorbis"));
        assert_eq!(mv.audio_channels, Some(1));
        assert_eq!(mv.audio_sample_rate, Some(44_100));

        // FLAC STREAMINFO.
        let mut flac = vec![0u8; 42];
        flac[..4].copy_from_slice(b"fLaC");
        flac[4] = 0x80; // last + STREAMINFO(0)
        flac[7] = 34;
        // 48000 Hz, 2 ch, 16 bps, 96000 samples (2.0 s).
        flac[18] = (48_000u32 >> 12) as u8;
        flac[19] = ((48_000u32 >> 4) & 0xFF) as u8;
        flac[20] = 1 << 1;
        flac[23] = (96_000u32 >> 16) as u8;
        flac[24] = ((96_000u32 >> 8) & 0xFF) as u8;
        flac[25] = (96_000u32 & 0xFF) as u8;
        let mf = probe_bytes(&flac, "flac").unwrap();
        assert_eq!(mf.audio_codec.as_deref(), Some("FLAC"));
        assert_eq!(mf.audio_channels, Some(2));
        assert_eq!(mf.audio_sample_rate, Some(48_000));
        assert!((mf.duration.unwrap() - 2.0).abs() < 0.01);

        // Minimal EBML WebM with Info + Tracks (VP9 video + Opus audio).
        let ebml_info = [0x44, 0x89, 0x84, 0x45, 0x00, 0x00, 0x00]; // Duration = 2048.0 ms
        let mut video_el = vec![0xB0, 0x82, 0x05, 0x00, 0xBA, 0x82, 0x02, 0xD0]; // 1280x720
        let mut t1 = vec![0x83, 0x81, 0x01, 0x86, 0x85];
        t1.extend_from_slice(b"V_VP9");
        t1.push(0xE0);
        t1.push(0x80 | video_el.len() as u8);
        t1.append(&mut video_el);
        let mut seg_body = vec![0x15, 0x49, 0xA9, 0x66, 0x80 | ebml_info.len() as u8];
        seg_body.extend_from_slice(&ebml_info);
        seg_body.extend_from_slice(&[0x16, 0x54, 0xAE, 0x6B]);
        let tracks_len = 2 + t1.len();
        seg_body.push(0x80 | tracks_len as u8);
        seg_body.push(0xAE);
        seg_body.push(0x80 | t1.len() as u8);
        seg_body.append(&mut t1);
        let mut webm = vec![0x1A, 0x45, 0xDF, 0xA3, 0x80, 0x18, 0x53, 0x80, 0x67, 0x80 | seg_body.len() as u8];
        webm.append(&mut seg_body);
        let me = probe_bytes(&webm, "webm").unwrap();
        assert_eq!(me.video_codec.as_deref(), Some("VP9"));
        assert_eq!(me.resolution, Some((1280, 720)));
        assert!((me.duration.unwrap() - 2.048).abs() < 0.01);

        // Truncated / garbage inputs return None without panicking.
        for bad in [&[][..], b"garbage", b"RIFF\x01\x02", b"OggS", b"fLaC\x00", b"\x1A\x45\xDF\xA3\xFF", b"ID3\x03\x00\x00\xFF\xFF\xFF\xFF"] {
            assert!(probe_bytes(bad, "mp4").is_none());
        }
        // Short 0-3 byte MP3 inputs must not panic in parse_mp3.
        for bad in [&[][..], b"\xFF", b"\xFF\xE0", b"\xFF\xE0\x14"] {
            assert!(probe_bytes(bad, "mp3").is_none());
        }
        // Sanitization strips control/bidi characters and caps untrusted codec labels.
        assert_eq!(sanitize_codec_label("  A\x00B\u{202E}C\n  "), Some("ABC".into()));
        assert_eq!(sanitize_codec_label("\x1b\u{2066}\n"), None);
        assert_eq!(sanitize_codec_label(&"X".repeat(128)).unwrap().len(), 32);
    }

    #[test]
    fn mp3_vbr_xing_and_ebml_overflow_and_ogg_eos() {
        // MPEG-1 Layer III mono 44.1 kHz with Xing header: 100 frames => ~2.612 s.
        let mut mp3 = vec![0u8; 4 + 17 + 12];
        mp3[0..4].copy_from_slice(&[0xFF, 0xFB, 0x10, 0xC0]); // MPEG1 L3, 32 kbps, 44.1 kHz, mono
        mp3[21..25].copy_from_slice(b"Xing");
        mp3[25..29].copy_from_slice(&1u32.to_be_bytes());
        mp3[29..33].copy_from_slice(&100u32.to_be_bytes());
        let mm = probe_bytes(&mp3, "mp3").expect("xing mp3");
        let expected = (100.0 * 1152.0) / 44_100.0;
        assert!((mm.duration.unwrap() - expected).abs() < 0.01, "{mm:?}");

        // Without Xing/VBRI header, duration is omitted rather than guessing CBR.
        let cbr_no_tag = [0xFF, 0xFB, 0x90, 0x00, 0x00, 0x00, 0x00, 0x00];
        let mc = probe_bytes(&cbr_no_tag, "mp3").expect("headerless mp3");
        assert!(mc.duration.is_none(), "must not guess CBR duration: {mc:?}");

        // Ogg tail scanner ignores fake "OggS" without version 0 + EOS flag.
        let mut tail = vec![0u8; 40];
        tail[0..4].copy_from_slice(b"OggS");
        tail[4] = 0; // version 0
        tail[5] = 0x04; // EOS
        tail[6..14].copy_from_slice(&48_000u64.to_le_bytes());
        tail[20..24].copy_from_slice(b"OggS");
        tail[24] = 0;
        tail[25] = 0x00; // not EOS (must be skipped)
        tail[26..34].copy_from_slice(&999_999u64.to_le_bytes());
        assert_eq!(ogg_duration_from_tail(&tail, 48_000), Some(1.0));
    }

    #[test]
    fn properties_dialog_probes_local_media_and_drops_stale_ids() {
        let dir = std::env::temp_dir().join(format!("oe-prop-media-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tone.wav"), crate::tone_wav(1)).unwrap();
        let mut s = crate::init();
        let loc = crate::model::Location::Local(dir.clone());
        let entries = crate::model::read_local(&dir, true).unwrap();
        s.panes[0].go(loc.clone());
        s.panes[0].set_entries(Ok(entries.clone()));
        crate::actions::properties_of(&mut s, 0, loc, entries);
        let id = match &s.dialog {
            Some(crate::actions::Dialog::Properties(p)) => {
                assert!(p.media_loading);
                p.id
            }
            _ => panic!("expected Properties dialog"),
        };
        // Stale update for another ID is ignored.
        crate::actions::props_update(&mut s, id + 99, crate::actions::PropUpdate::Media(None));
        assert!(matches!(&s.dialog, Some(crate::actions::Dialog::Properties(p)) if p.media_loading));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            crate::poll(&mut s, 0.0, &mut rune::Tx::default());
            if matches!(&s.dialog, Some(crate::actions::Dialog::Properties(p)) if !p.media_loading) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        match &s.dialog {
            Some(crate::actions::Dialog::Properties(p)) => {
                assert!(!p.media_loading);
                assert_eq!(p.media.as_ref().and_then(|m| m.audio_codec.as_deref()), Some("PCM"));
            }
            _ => panic!("expected Properties dialog"),
        }
        crate::actions::close_properties(&mut s);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
