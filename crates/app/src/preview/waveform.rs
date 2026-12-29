//! Real, interactive audio waveform backed by Rune's `AudioClip` + `WaveformBuilder` /
//! `WaveformMipmap`, rendered off the UI thread with clean decoding/unavailable fallbacks and
//! click-or-drag seeking.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use openexplorer_i18n::t;
use rune::{
    Align, AudioClip, AudioTrim, Cursor, Drag, Phase, Player, PointerEvent, Shape, Waker, canvas,
    el, row, text,
};
use rune_kit::{Kit, Spinner};

use super::lightbox::format_media_time;
use super::media::seek;
use crate::{Msg, State, ui};

/// Maximum file size decoded into an in-memory waveform (`64 MiB`).
pub(super) const MAX_WAVEFORM_BYTES: u64 = super::CAP;
/// Number of vertical peak/RMS bars drawn across the waveform strip.
pub(super) const BAR_COUNT: usize = 96;
/// Logical dimensions of the interactive waveform strip inside the 520 pt audio card.
pub(super) const WAVEFORM_W: f32 = 472.0;
pub(super) const WAVEFORM_H: f32 = 88.0;
const WAVEFORM_PAD_X: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct WaveformBar {
    pub(super) peak: f32,
    pub(super) rms: f32,
}

#[derive(Default)]
pub(super) enum WaveformSlot {
    #[default]
    Idle,
    Decoding,
    Building {
        job: rune::WaveformJob,
        last_pct: u8,
    },
    Ready {
        bars: Vec<WaveformBar>,
    },
    Unavailable,
}

#[derive(Default)]
pub(super) struct AudioWaveform {
    pub(super) slot: WaveformSlot,
    pub(super) hover_frac: Option<f32>,
    pub(super) hovered: bool,
    pub(super) dragging: bool,
}

impl AudioWaveform {
    /// Cancels any running `WaveformJob` and resets hover/drag state.
    pub(super) fn cancel(&mut self) {
        if let WaveformSlot::Building { job, .. } = &self.slot {
            job.cancel();
        }
        self.slot = WaveformSlot::Idle;
        self.hover_frac = None;
        self.hovered = false;
        self.dragging = false;
    }

    pub(super) fn is_pending(&self) -> bool {
        matches!(self.slot, WaveformSlot::Decoding | WaveformSlot::Building { .. })
    }

    /// Polls an active `WaveformJob`, transitioning to `Ready` or `Unavailable` when done.
    pub(super) fn poll(&mut self) -> bool {
        let WaveformSlot::Building { job, last_pct } = &mut self.slot else {
            return false;
        };
        if let Some(mipmap) = job.mipmap() {
            let bars = extract_bars(&mipmap, BAR_COUNT);
            self.slot = WaveformSlot::Ready { bars };
            return true;
        }
        if job.error().is_some() {
            self.slot = WaveformSlot::Unavailable;
            return true;
        }
        let pct = (job.progress().fraction() * 100.0).round().clamp(0.0, 100.0) as u8;
        if pct != *last_pct {
            *last_pct = pct;
            return true;
        }
        false
    }
}

/// Samples `mipmap` into `count` normalized peak/RMS bars in `0.0..=1.0`.
pub(super) fn extract_bars(mipmap: &rune::WaveformMipmap, count: usize) -> Vec<WaveformBar> {
    if count == 0 || mipmap.total_frames() == 0 {
        return Vec::new();
    }
    let bins = mipmap.query_range(0, mipmap.total_frames(), count);
    let max_peak = bins
        .iter()
        .map(|b| b.peak())
        .filter(|p| p.is_finite())
        .fold(0.0f32, f32::max);
    let norm = if max_peak > 1e-4 { max_peak } else { 1.0 };
    bins.into_iter()
        .map(|b| WaveformBar {
            peak: (b.peak() / norm).clamp(0.0, 1.0),
            rms: (b.rms / norm).clamp(0.0, 1.0),
        })
        .collect()
}

/// Maps local pointer X inside the waveform strip to a clamped `0.0..=1.0` seek fraction.
pub(super) fn seek_fraction(x: f32, width: f32) -> f32 {
    let inner = (width - WAVEFORM_PAD_X * 2.0).max(1.0);
    ((x - WAVEFORM_PAD_X) / inner).clamp(0.0, 1.0)
}

fn spawn_decode(
    s: &mut State,
    seq: u64,
    latest: Arc<AtomicU64>,
    waker: Waker,
    decode: impl FnOnce() -> Result<AudioClip, String> + Send + 'static,
) {
    let Some(lb) = &mut s.preview else { return };
    lb.waveform.slot = WaveformSlot::Decoding;
    crate::background(s, move |emit| {
        if latest.load(Ordering::Relaxed) != seq {
            return;
        }
        let res = crate::catch_panic(t!("preview.read_the_file"), || {
            let clip = decode()?;
            if latest.load(Ordering::Relaxed) != seq {
                return Err(String::new());
            }
            rune::WaveformBuilder::new(Arc::new(clip))
                .config(rune::WaveformConfig::new().base_samples_per_bin(256).max_levels(16))
                .waker(waker)
                .start()
                .map_err(|e| e.to_string())
        });
        emit(Msg::PreviewWaveform { seq, result: res.map_err(|_| ()) });
    });
}

/// Starts off-UI-thread decoding and `WaveformBuilder` extraction for a local audio file.
pub(super) fn start_local(
    s: &mut State,
    path: PathBuf,
    size: Option<u64>,
    seq: u64,
    latest: Arc<AtomicU64>,
    waker: Waker,
) {
    if size.is_some_and(|n| n > MAX_WAVEFORM_BYTES) {
        if let Some(lb) = &mut s.preview {
            lb.waveform.slot = WaveformSlot::Unavailable;
        }
        return;
    }
    spawn_decode(s, seq, latest, waker, move || {
        use std::io::Read;
        if !std::fs::metadata(&path).map_err(|e| e.to_string())?.is_file() {
            return Err("not a regular file".into());
        }
        let file = std::fs::File::open(&path).map_err(|e| e.to_string())?;
        if !file.metadata().map_err(|e| e.to_string())?.is_file() {
            return Err("not a regular file".into());
        }
        let mut buf = Vec::new();
        file.take(MAX_WAVEFORM_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|e| e.to_string())?;
        if buf.len() as u64 > MAX_WAVEFORM_BYTES {
            return Err("too large".into());
        }
        let ext = path.extension().and_then(|x| x.to_str()).unwrap_or("");
        let hint = (!ext.is_empty()).then_some(ext);
        AudioClip::decode_with_hint(buf, hint, AudioTrim::Auto).map_err(|e| e.to_string())
    });
}

/// Starts off-UI-thread decoding and `WaveformBuilder` extraction for buffered remote audio bytes.
pub(super) fn start_bytes(
    s: &mut State,
    bytes: Arc<[u8]>,
    ext: String,
    seq: u64,
    latest: Arc<AtomicU64>,
    waker: Waker,
) {
    if bytes.len() as u64 > MAX_WAVEFORM_BYTES {
        if let Some(lb) = &mut s.preview {
            lb.waveform.slot = WaveformSlot::Unavailable;
        }
        return;
    }
    spawn_decode(s, seq, latest, waker, move || {
        let hint = (!ext.is_empty()).then_some(ext.as_str());
        AudioClip::decode_with_hint(bytes.to_vec(), hint, AudioTrim::Auto)
            .map_err(|e| e.to_string())
    });
}

/// Installs a started `WaveformJob` for preview `seq`, cancelling it at once if stale.
pub fn arrived(s: &mut State, seq: u64, result: Result<rune::WaveformJob, ()>) {
    let Some(lb) = &mut s.preview else {
        if let Ok(job) = result {
            job.cancel();
        }
        return;
    };
    if lb.seq != seq || !matches!(lb.shown, super::Shown::Media(_)) {
        if let Ok(job) = result {
            job.cancel();
        }
        return;
    }
    lb.waveform.slot = match result {
        Ok(job) => WaveformSlot::Building { job, last_pct: 0 },
        Err(()) => WaveformSlot::Unavailable,
    };
}

fn on_waveform_move(s: &mut State, ev: PointerEvent) {
    let Some(lb) = &mut s.preview else { return };
    if lb.waveform.dragging {
        return;
    }
    lb.waveform.hover_frac = Some(seek_fraction(ev.x, ev.w.max(1.0)));
}

fn on_waveform_hover(s: &mut State, hovered: bool) {
    let Some(lb) = &mut s.preview else { return };
    lb.waveform.hovered = hovered;
    if !hovered && !lb.waveform.dragging {
        lb.waveform.hover_frac = None;
    }
}

fn on_waveform_drag(s: &mut State, d: &Drag) {
    let frac = seek_fraction(d.x, d.w.max(1.0));
    let dur = super::media::player(s).and_then(|p| p.duration().filter(|v| v.is_finite() && *v > 0.0));
    if d.cancelled {
        if let Some(lb) = &mut s.preview {
            lb.waveform.dragging = false;
            lb.waveform.hover_frac = None;
        }
        return;
    }
    if let Some(lb) = &mut s.preview {
        match d.phase {
            Phase::Down | Phase::Move => {
                lb.waveform.dragging = true;
                lb.waveform.hover_frac = Some(frac);
            }
            Phase::Up => {
                lb.waveform.dragging = false;
                lb.waveform.hover_frac = lb.waveform.hovered.then_some(frac);
            }
        }
    }
    if let Some(d_secs) = dur {
        let done = matches!(d.phase, Phase::Up);
        seek(s, f64::from(frac) * d_secs, done);
    }
}

/// Renders the waveform section (interactive bars, loading fallback, or `None` when unavailable).
pub(super) fn view(k: &Kit, wf: &AudioWaveform, player: &Player) -> Option<rune::El> {
    let (_, _, accent_ink) = ui::tone(k, ui::Tone::Orange);
    let surface = k.alpha(k.c.text_base, if k.dark { 0.06 } else { 0.04 });
    match &wf.slot {
        WaveformSlot::Ready { bars, .. } if !bars.is_empty() => {
            let dur = player.duration().filter(|d| d.is_finite() && *d > 0.0);
            let play_frac = dur.map_or(0.0, |d| (player.time().clamp(0.0, d) / d) as f32);
            let hover_frac = wf.hover_frac;
            let shape = build_waveform_shape(k, bars, play_frac, hover_frac, accent_ink);

            let mut container = el()
                .key("preview-media-waveform")
                .w(WAVEFORM_W)
                .h(WAVEFORM_H)
                .radius(8.0)
                .fill(surface)
                .clip_rounded(8.0)
                .cursor(Cursor::Pointer)
                .role("slider")
                .label(t!("preview.waveform"))
                .on_background_press(|_: &mut State| {})
                .on_pointer_move_local(|s: &mut State, ev, _| on_waveform_move(s, ev))
                .on_hover_change(|s: &mut State, h, _| on_waveform_hover(s, h))
                .on_drag(|s: &mut State, d, _| on_waveform_drag(s, d))
                .child(canvas(shape).size(WAVEFORM_W, WAVEFORM_H));

            if let (Some(hf), Some(d_secs)) = (hover_frac, dur) {
                let time_txt = format_media_time(f64::from(hf) * d_secs);
                let est_w = (time_txt.len() as f32 * 6.5 + 12.0).max(40.0);
                let inner_w = WAVEFORM_W - WAVEFORM_PAD_X * 2.0;
                let cx = WAVEFORM_PAD_X + hf * inner_w;
                let x = (cx - est_w / 2.0).clamp(4.0, (WAVEFORM_W - est_w - 4.0).max(4.0));
                let tip = row()
                    .h(18.0)
                    .px(6.0)
                    .center()
                    .radius(5.0)
                    .fill(ui::popup_fill(k))
                    .border(1.0, k.alpha(k.c.text_base, if k.dark { 0.14 } else { 0.12 }))
                    .child(
                        text(time_txt)
                            .font(k.ty.text_xsmall.features("'tnum' 1"))
                            .color(k.c.text_base)
                            .align(Align::Center),
                    )
                    .absolute(x, 4.0);
                container = container.child(tip);
            }
            Some(container)
        }
        WaveformSlot::Decoding | WaveformSlot::Building { .. } => {
            let strip = row()
                .key("preview-media-waveform-loading")
                .w(WAVEFORM_W)
                .h(44.0)
                .radius(8.0)
                .fill(surface)
                .gap(8.0)
                .center()
                .on_background_press(|_: &mut State| {})
                .child(Spinner::new().size(14.0).color(k.c.text_muted).build(k))
                .child(text(t!("preview.waveform_loading")).font(k.ty.text_xsmall).color(k.c.text_muted));
            Some(strip)
        }
        WaveformSlot::Ready { .. } | WaveformSlot::Idle | WaveformSlot::Unavailable => None,
    }
}

fn build_waveform_shape(
    k: &Kit,
    bars: &[WaveformBar],
    play_frac: f32,
    hover_frac: Option<f32>,
    accent_ink: rune::Color,
) -> Shape {
    let n = bars.len();
    let inner_w = WAVEFORM_W - WAVEFORM_PAD_X * 2.0;
    let slot_w = inner_w / n as f32;
    let bar_w = (slot_w * 0.58).clamp(2.0, 4.0);
    let mid_y = WAVEFORM_H / 2.0;
    let max_half_h = (WAVEFORM_H - 18.0) / 2.0;

    let played_col = accent_ink;
    let hover_col = k.alpha(accent_ink, if k.dark { 0.55 } else { 0.45 });
    let unplayed_col = k.alpha(k.c.text_base, if k.dark { 0.22 } else { 0.16 });
    let rms_played_col = k.alpha(accent_ink, 0.35);

    let mut shape = Shape::with_capacity(n * 2 + 2);
    for (i, bar) in bars.iter().enumerate() {
        let frac = (i as f32 + 0.5) / n as f32;
        let x = WAVEFORM_PAD_X + (i as f32) * slot_w + (slot_w - bar_w) / 2.0;
        let peak_h = (bar.peak * max_half_h).max(2.0);
        let in_hover = hover_frac.is_some_and(|hf| {
            let lo = play_frac.min(hf);
            let hi = play_frac.max(hf);
            frac > lo && frac <= hi
        });
        let color = if frac <= play_frac {
            played_col
        } else if in_hover {
            hover_col
        } else {
            unplayed_col
        };
        let radius = bar_w / 2.0;
        shape = shape.rounded_rect([x, mid_y - peak_h, bar_w, peak_h * 2.0], radius, color);
        if frac <= play_frac && bar.rms > 0.05 {
            let rms_h = (bar.rms * max_half_h).max(1.5).min(peak_h);
            shape = shape.rounded_rect([x, mid_y - rms_h, bar_w, rms_h * 2.0], radius, rms_played_col);
        }
    }

    if let Some(hf) = hover_frac {
        let hx = WAVEFORM_PAD_X + hf * inner_w;
        shape = shape.rect([hx - 0.5, 4.0, 1.0, WAVEFORM_H - 8.0], k.alpha(k.c.text_base, 0.35));
    }
    let px = WAVEFORM_PAD_X + play_frac * inner_w;
    shape = shape.rounded_rect([px - 1.0, 6.0, 2.0, WAVEFORM_H - 12.0], 1.0, accent_ink);
    shape
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_normalized_bars_from_modulated_and_silent_wav() {
        let wav = crate::scenes::media::modulated_wav(2);
        let clip = AudioClip::from_wav_bytes(&wav).unwrap();
        let job = rune::WaveformBuilder::new(Arc::new(clip))
            .config(rune::WaveformConfig::new().base_samples_per_bin(256).max_levels(16))
            .start()
            .unwrap();
        let mipmap = job.wait().unwrap();
        let bars = extract_bars(&mipmap, BAR_COUNT);
        assert_eq!(bars.len(), BAR_COUNT);
        assert!(bars.iter().all(|b| (0.0..=1.0).contains(&b.peak) && (0.0..=1.0).contains(&b.rms)));
        let min_peak = bars.iter().map(|b| b.peak).fold(1.0f32, f32::min);
        let max_peak = bars.iter().map(|b| b.peak).fold(0.0f32, f32::max);
        assert!(max_peak - min_peak > 0.3, "modulated wav should show varied peaks: {min_peak}..{max_peak}");

        // Silent PCM stays finite and zeroed.
        let silent = AudioClip::from_pcm_f32(22_050, 1, vec![0.0; 22_050]).unwrap();
        let sj = rune::WaveformBuilder::new(Arc::new(silent)).start().unwrap();
        let sbars = extract_bars(&sj.wait().unwrap(), 16);
        assert_eq!(sbars.len(), 16);
        assert!(sbars.iter().all(|b| b.peak == 0.0 && b.rms == 0.0));
    }

    #[test]
    fn seek_fraction_clamps_and_stale_waveform_job_cancels() {
        assert_eq!(seek_fraction(-10.0, WAVEFORM_W), 0.0);
        assert_eq!(seek_fraction(WAVEFORM_PAD_X, WAVEFORM_W), 0.0);
        assert!((seek_fraction(WAVEFORM_W / 2.0, WAVEFORM_W) - 0.5).abs() < 1e-4);
        assert_eq!(seek_fraction(WAVEFORM_W - WAVEFORM_PAD_X, WAVEFORM_W), 1.0);
        assert_eq!(seek_fraction(WAVEFORM_W + 50.0, WAVEFORM_W), 1.0);

        let clip = AudioClip::from_wav_bytes(&crate::tone_wav(1)).unwrap();
        let job = rune::WaveformBuilder::new(Arc::new(clip)).start().unwrap();
        let mut s = crate::init();
        arrived(&mut s, 99, Ok(job));
        assert!(s.preview.is_none());
    }

    #[test]
    fn headless_runtime_renders_waveform_seeks_on_click_and_shows_media_info() {
        let dir = std::env::temp_dir().join(format!("oe-wf-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("song.wav"), crate::scenes::media::modulated_wav(2)).unwrap();

        let mut s = crate::init();
        s.panes[0] = crate::model::Pane::new(crate::model::Location::Local(dir.clone()));
        crate::load(&mut s, 0);
        s.panes[0].cursor = Some("song.wav".into());
        s.panes[0].selected = ["song.wav".to_string()].into();
        s.previews.start(rune::ImageCache::new(Arc::new(|| {})));
        s.waker = Some(Arc::new(|| {}));
        assert!(super::super::open(&mut s, 0));

        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut ready = false;
        while std::time::Instant::now() < deadline {
            rt.update(|s, tx| {
                crate::poll_wait(s, 0.0, tx, std::time::Duration::from_millis(20));
                if let Some(lb) = &mut s.preview {
                    lb.waveform.poll();
                    let dur_ok = !cfg!(any(windows, target_os = "macos"))
                        || matches!(&lb.shown, super::super::Shown::Media(p) if p.duration().is_some_and(|d| d > 0.0));
                    ready = matches!(lb.waveform.slot, WaveformSlot::Ready { .. })
                        && lb.media_info.is_some()
                        && dur_ok;
                }
            });
            rt.frame(1.0 / 60.0);
            if ready {
                break;
            }
        }
        assert!(ready, "expected waveform and media_info to finish decoding");

        let els = rt.elements();
        let wf = els
            .iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some("preview-media-waveform"))
            .expect("preview-media-waveform must render");
        assert!(
            els.iter().any(|e| !e.exiting && e.key.as_deref() == Some("preview-media-info")),
            "preview-media-info chip must render"
        );

        let wf_rect = wf.target;
        let x = wf_rect[0] + wf_rect[2] * 0.75;
        let y = wf_rect[1] + wf_rect[3] * 0.5;
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }

        let mut time_after = 0.0;
        let mut dur = 0.0;
        let mut hover_after = Some(0.0);
        rt.update(|s, _| {
            if let Some(p) = super::super::media::player(s) {
                time_after = p.time();
                dur = p.duration().unwrap_or(0.0);
            }
            hover_after = s.preview.as_ref().and_then(|lb| lb.waveform.hover_frac);
        });
        if cfg!(any(windows, target_os = "macos")) {
            assert!(dur > 0.0, "expected native player duration on Windows/macOS");
            assert!(
                time_after > dur * 0.5,
                "clicking at 75% of waveform should seek past halfway: {time_after}/{dur}"
            );
        }
        assert!(hover_after.is_some(), "pointer remains hovered over waveform after click");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
