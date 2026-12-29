//! Video timeline hover/scrub floating thumbnail preview powered by Rune's `ThumbnailStripPool`
//! (cancelable per-scope generations and bounded LRU memory).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use rune::media::native_surface::{ByteFrame, Format};
use rune::{
    Align, ColorInfo, DecodedThumbnail, DisplayGeometry, GopDecodeRequest, GopDecoderFactory,
    GopDecoderSession, GopIndex, Pixels, PointerEvent, RationalTime, StripScopeId,
    ThumbnailAssetId, ThumbnailCacheBudget, ThumbnailPoolConfig, ThumbnailPrecision,
    ThumbnailQuality, ThumbnailSizeSpec, ThumbnailSlotState, ThumbnailStripError,
    ThumbnailStripHandle, ThumbnailStripPool, ThumbnailStripRequest, Thumbnails, VideoFrame,
    Waker, col, el, row, text,
};
use rune_kit::{Kit, Spinner};

use super::EDGE;
use super::lightbox::{MEDIA_BAR_W, format_media_time};
use crate::{State, ui};

/// Hard ceiling on cached scrub thumbnails across the app (`48 entries`, `16 MiB`).
pub(super) const SCRUB_CACHE_ENTRIES: usize = 48;
pub(super) const SCRUB_CACHE_BYTES: u64 = 16 * 1024 * 1024;
const SCRUB_DECODE_MAX_W: u32 = 200;
const SCRUB_DECODE_MAX_H: u32 = 120;
const SCRUB_SHOW_MAX_W: f32 = 176.0;
const SCRUB_SHOW_MAX_H: f32 = 100.0;
const SCRUB_CARD_PAD: f32 = 6.0;

#[derive(Clone)]
struct VideoAssetSpec {
    path: PathBuf,
    geometry: DisplayGeometry,
}

/// Pluggable `GopDecoderFactory` bridging `ThumbnailStripPool` to Rune's native `Thumbnails`
/// extractor for local video files.
#[derive(Default)]
struct LocalVideoGopFactory {
    assets: Arc<Mutex<HashMap<ThumbnailAssetId, VideoAssetSpec>>>,
}

impl LocalVideoGopFactory {
    fn register(&self, id: ThumbnailAssetId, path: PathBuf, size: Option<(u32, u32)>) {
        let [w, h] = size.map(|(w, h)| [w.max(1), h.max(1)]).unwrap_or([320, 180]);
        let geometry = DisplayGeometry::from_coded([w, h])
            .unwrap_or_else(|_| DisplayGeometry::from_coded([320, 180]).unwrap());
        self.assets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, VideoAssetSpec { path, geometry });
    }

    fn unregister(&self, id: ThumbnailAssetId) {
        self.assets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
    }
}

impl GopDecoderFactory for LocalVideoGopFactory {
    fn open(
        &self,
        asset_id: ThumbnailAssetId,
    ) -> Result<Box<dyn GopDecoderSession>, ThumbnailStripError> {
        let spec = self
            .assets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&asset_id)
            .cloned()
            .ok_or_else(|| ThumbnailStripError::DecoderOpenFailed("video asset not registered".into()))?;
        Ok(Box::new(LocalVideoGopSession { spec }))
    }
}

struct LocalVideoGopSession {
    spec: VideoAssetSpec,
}

impl GopDecoderSession for LocalVideoGopSession {
    fn gop_index(&self) -> GopIndex {
        GopIndex::default()
    }

    fn source_geometry(&self) -> DisplayGeometry {
        self.spec.geometry
    }

    fn decode_gop_batch(
        &mut self,
        request: &GopDecodeRequest,
        cancel: &rune::StripCancelToken,
        on_frame: &mut dyn FnMut(DecodedThumbnail),
    ) -> Result<(), ThumbnailStripError> {
        if cancel.is_cancelled() {
            return Err(ThumbnailStripError::Cancelled);
        }
        let max_side = match request.size_spec.mode {
            rune::ThumbnailSizeMode::FitBox { max_width, max_height } => max_width.max(max_height),
            rune::ThumbnailSizeMode::FixedHeight { height, max_width } => height.max(max_width),
            rune::ThumbnailSizeMode::FixedWidth { width, max_height } => width.max(max_height),
        };
        let times: Vec<f64> = request.targets.iter().map(|t| t.as_secs_f64().max(0.0)).collect();
        let signal = Arc::new((Mutex::new(false), Condvar::new()));
        let sig_w = signal.clone();
        let waker: Waker = Arc::new(move || {
            let (lock, cv) = &*sig_w;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cv.notify_all();
        });
        let strip = Thumbnails::request(self.spec.path.as_path())
            .times(times)
            .max_size(max_side)
            .precision(ThumbnailPrecision::NearestKeyframe)
            .waker(waker)
            .start();

        loop {
            if cancel.is_cancelled() {
                strip.cancel();
                return Err(ThumbnailStripError::Cancelled);
            }
            if strip.is_done() {
                break;
            }
            let (lock, cv) = &*signal;
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            if !*g {
                g = cv
                    .wait_timeout(g, Duration::from_millis(15))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
            *g = false;
        }

        for (idx, &requested_pts) in request.targets.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(ThumbnailStripError::Cancelled);
            }
            let Some(thumb) = strip.frame(idx) else {
                continue;
            };
            if let Some(err) = thumb.error() {
                return Err(ThumbnailStripError::DecodeFailed(err.to_string()));
            }
            let Some((w, h, rgba)) = thumb.pixels().to_rgba() else {
                return Err(ThumbnailStripError::DecodeFailed("empty thumbnail frame".into()));
            };
            let byte_frame = ByteFrame::new(w, h, Format::Rgbx, ColorInfo::default(), [rgba, Vec::new()]);
            let frame_id = ((request.asset_id.get() & 0xFFFF_FFFF) << 16) | (idx as u64);
            let frame = VideoFrame::from_bytes(byte_frame, frame_id)?;
            let geom = DisplayGeometry::from_coded([w, h])?;
            let layout = rune::resolve_thumbnail_layout(&geom, request.size_spec)?;
            let actual_secs = thumb.actual_time().unwrap_or_else(|| requested_pts.as_secs_f64());
            let actual_pts = RationalTime::from_micros((actual_secs.max(0.0) * 1_000_000.0).round() as i64);
            on_frame(DecodedThumbnail {
                requested_pts,
                actual_pts,
                frame,
                layout,
                // Rune's ThumbnailStripPool settles & caches requested target slots only on Exact
                // (KeyframePreview is reserved for progressive GOP previews keyed by seek_pts).
                quality: ThumbnailQuality::Exact,
            });
        }
        Ok(())
    }
}

/// Shared bounded `ThumbnailStripPool` owned by `Previews`.
pub(super) struct ScrubPool {
    factory: Arc<LocalVideoGopFactory>,
    pool: ThumbnailStripPool,
}

impl ScrubPool {
    pub(super) fn new() -> Self {
        let factory = Arc::new(LocalVideoGopFactory::default());
        let config = ThumbnailPoolConfig::new()
            .with_max_workers(2)
            .with_max_idle_decoders(2)
            .with_progressive_keyframes(false)
            .with_cache_budget(ThumbnailCacheBudget::new(SCRUB_CACHE_ENTRIES, SCRUB_CACHE_BYTES));
        let pool = ThumbnailStripPool::new(config, factory.clone());
        Self { factory, pool }
    }

    pub(super) fn register(&self, id: ThumbnailAssetId, path: PathBuf, size: Option<(u32, u32)>) {
        self.factory.register(id, path, size);
    }

    pub(super) fn unregister(&self, id: ThumbnailAssetId) {
        self.factory.unregister(id);
        let _ = self.pool.evict_asset(id);
    }

    pub(super) fn trim_memory(&self) {
        let _ = self.pool.cache().clear();
        let _ = self.pool.clear_idle_decoders();
    }

    fn size_spec() -> ThumbnailSizeSpec {
        ThumbnailSizeSpec::fit_box(SCRUB_DECODE_MAX_W, SCRUB_DECODE_MAX_H)
    }

    fn get_cached(&self, asset_id: ThumbnailAssetId, pts: RationalTime) -> Option<(Pixels, [u32; 2])> {
        let sample = self.pool.cache().get_best(asset_id, pts, Self::size_spec(), true)?;
        sample_to_pixels(&sample)
    }

    fn request(
        &self,
        asset_id: ThumbnailAssetId,
        pts: RationalTime,
        scope: StripScopeId,
        waker: Option<Waker>,
    ) -> ThumbnailStripHandle {
        let mut req = ThumbnailStripRequest::new(asset_id)
            .at(pts)
            .size_spec(Self::size_spec())
            .replace_scope(scope)
            .priority(10);
        if let Some(w) = waker {
            req = req.waker(w);
        }
        self.pool.samples_at_timestamps(req)
    }

    fn cancel_scope(&self, scope: StripScopeId) {
        let _ = self.pool.advance_scope(scope);
    }
}

fn sample_to_pixels(sample: &rune::ThumbnailSample) -> Option<(Pixels, [u32; 2])> {
    let bf = sample.frame.as_bytes()?;
    let (w, h) = (bf.width, bf.height);
    if w == 0 || h == 0 {
        return None;
    }
    let mut rgba = bf.planes[0].clone();
    if matches!(bf.format, Format::Rgbx | Format::Bgrx) {
        for px in rgba.as_chunks_mut::<4>().0 {
            if matches!(bf.format, Format::Bgrx) {
                px.swap(0, 2);
            }
            px[3] = 255;
        }
    }
    Some((Pixels::from_rgba(w, h, rgba), [w, h]))
}

/// Quantizes `secs` onto a coarse timeline bucket so minor mouse jitter reuses cached frames.
pub(super) fn quantize_timestamp(secs: f64, duration: f64) -> RationalTime {
    if !secs.is_finite() || !duration.is_finite() || duration <= 0.0 {
        return RationalTime::from_micros(0);
    }
    let step = (duration / 60.0).clamp(0.25, 5.0);
    let max_t = (duration - 0.05).max(0.0);
    let snapped = ((secs.clamp(0.0, max_t)) / step).round() * step;
    let clamped = snapped.clamp(0.0, max_t);
    RationalTime::from_micros((clamped * 1_000_000.0).round() as i64)
}

/// Per-preview hover/drag thumbnail scrubber state stored on `Lightbox`.
pub(super) struct VideoScrubber {
    pub(super) asset_id: Option<ThumbnailAssetId>,
    pub(super) scope: StripScopeId,
    pub(super) hover_frac: Option<f32>,
    pub(super) hover_secs: Option<f64>,
    pub(super) hover_window_x: Option<f32>,
    pub(super) hovered: bool,
    pub(super) track_rect: Option<(f32, f32)>,
    pub(super) dragging: bool,
    pub(super) active_bucket: Option<RationalTime>,
    pub(super) pending: Option<ThumbnailStripHandle>,
    pub(super) shown_thumb: Option<(Pixels, [u32; 2])>,
    pub(super) scene_scrub_frac: Option<f32>,
}

impl Default for VideoScrubber {
    fn default() -> Self {
        Self {
            asset_id: None,
            scope: StripScopeId::new(0),
            hover_frac: None,
            hover_secs: None,
            hover_window_x: None,
            hovered: false,
            track_rect: None,
            dragging: false,
            active_bucket: None,
            pending: None,
            shown_thumb: None,
            scene_scrub_frac: None,
        }
    }
}

impl VideoScrubber {
    pub(super) fn clear_state(&mut self) {
        if let Some(h) = self.pending.take() {
            h.cancel();
        }
        self.asset_id = None;
        self.hover_frac = None;
        self.hover_secs = None;
        self.hover_window_x = None;
        self.hovered = false;
        self.track_rect = None;
        self.dragging = false;
        self.active_bucket = None;
        self.shown_thumb = None;
        self.scene_scrub_frac = None;
    }

    pub(super) fn is_pending(&self) -> bool {
        self.pending.as_ref().is_some_and(|h| !h.is_done())
    }

    pub(super) fn poll(&mut self) -> bool {
        let Some(handle) = &self.pending else {
            return false;
        };
        match handle.slot(0) {
            Some(ThumbnailSlotState::Ready(sample)) => {
                if let Some(pair) = sample_to_pixels(&sample) {
                    self.shown_thumb = Some(pair);
                }
                self.pending = None;
                true
            }
            Some(ThumbnailSlotState::Failed(_)) => {
                self.pending = None;
                self.shown_thumb = None;
                true
            }
            Some(ThumbnailSlotState::Cancelled) => {
                self.pending = None;
                true
            }
            _ => false,
        }
    }

    fn update_target(
        &mut self,
        pool: &ScrubPool,
        secs: f64,
        dur: f64,
        waker: Option<Waker>,
    ) {
        let Some(asset_id) = self.asset_id else {
            return;
        };
        let bucket = quantize_timestamp(secs, dur);
        if self.active_bucket == Some(bucket) {
            return;
        }
        self.active_bucket = Some(bucket);
        if let Some(hit) = pool.get_cached(asset_id, bucket) {
            if let Some(h) = self.pending.take() {
                h.cancel();
            }
            self.shown_thumb = Some(hit);
            return;
        }
        self.pending = Some(pool.request(asset_id, bucket, self.scope, waker));
    }
}

/// Releases any active scrub asset & pending decode belonging to the preview being closed/replaced.
pub(super) fn release(s: &mut State) {
    let old = s.preview.as_mut().map(|lb| {
        let asset = lb.scrubber.asset_id;
        let scope = lb.scrubber.scope;
        lb.scrubber.clear_state();
        (asset, scope)
    });
    if let (Some((asset, scope)), Some(pool)) = (old, s.previews.scrub_pool.as_ref()) {
        pool.cancel_scope(scope);
        if let Some(id) = asset {
            pool.unregister(id);
        }
    }
}

fn media_duration(s: &State) -> Option<f64> {
    super::media::player(s)
        .and_then(|p| p.duration().filter(|d| d.is_finite() && *d > 0.0))
        .or_else(|| {
            s.preview
                .as_ref()
                .and_then(|lb| lb.media_info.as_ref()?.duration)
                .filter(|d| d.is_finite() && *d > 0.0)
        })
}

/// Handles hover motion over the video scrub slider.
pub(super) fn on_hover_move(s: &mut State, ev: PointerEvent) {
    let Some(dur) = media_duration(s) else {
        return;
    };
    let w = ev.w.max(1.0);
    let frac = (ev.x / w).clamp(0.0, 1.0);
    let secs = f64::from(frac) * dur;
    let waker = s.waker.clone();
    let pool = s.previews.scrub_pool.as_ref();
    let Some(lb) = &mut s.preview else { return };
    if lb.scrubber.dragging {
        return;
    }
    lb.scrubber.hovered = true;
    lb.scrubber.track_rect = Some((ev.window_x - ev.x, ev.w));
    lb.scrubber.hover_frac = Some(frac);
    lb.scrubber.hover_secs = Some(secs);
    lb.scrubber.hover_window_x = Some(ev.window_x);
    if let Some(pool) = pool {
        lb.scrubber.update_target(pool, secs, dur, waker);
    }
}

/// Handles pointer enter/leave on the video scrub slider.
pub(super) fn on_hover_change(s: &mut State, hovered: bool) {
    let scope = {
        let Some(lb) = &mut s.preview else { return };
        lb.scrubber.hovered = hovered;
        if hovered || lb.scrubber.dragging {
            return;
        }
        clear_hover(&mut lb.scrubber)
    };
    if let Some(pool) = s.previews.scrub_pool.as_ref() {
        pool.cancel_scope(scope);
    }
}

fn clear_hover(sc: &mut VideoScrubber) -> StripScopeId {
    sc.hover_frac = None;
    sc.hover_secs = None;
    sc.hover_window_x = None;
    sc.active_bucket = None;
    sc.shown_thumb = None;
    if let Some(h) = sc.pending.take() {
        h.cancel();
    }
    sc.scope
}

/// Updates floating scrub preview while the user drags the video timeline slider.
pub(super) fn on_drag(s: &mut State, secs: f64, done: bool) {
    if !secs.is_finite() {
        return;
    }
    let Some(dur) = media_duration(s) else {
        return;
    };
    let frac = (secs / dur).clamp(0.0, 1.0) as f32;
    let waker = s.waker.clone();
    let pool = s.previews.scrub_pool.as_ref();
    let cancel_scope = {
        let Some(lb) = &mut s.preview else { return };
        if done {
            lb.scrubber.dragging = false;
            (!lb.scrubber.hovered).then(|| clear_hover(&mut lb.scrubber))
        } else {
            lb.scrubber.dragging = true;
            lb.scrubber.hover_frac = Some(frac);
            lb.scrubber.hover_secs = Some(secs.clamp(0.0, dur));
            lb.scrubber.hover_window_x = None;
            if let Some(pool) = pool {
                lb.scrubber.update_target(pool, secs, dur, waker);
            }
            None
        }
    };
    if let (Some(scope), Some(pool)) = (cancel_scope, pool) {
        pool.cancel_scope(scope);
    }
}

/// Applies a one-shot headless scene scrub fraction once duration is known.
pub(super) fn apply_scene_scrub(s: &mut State) {
    let frac = match s.preview.as_ref().and_then(|lb| lb.scrubber.scene_scrub_frac) {
        Some(f) => f,
        None => return,
    };
    let Some(dur) = media_duration(s) else { return };
    let secs = f64::from(frac.clamp(0.0, 1.0)) * dur;
    let waker = s.waker.clone();
    let pool = s.previews.scrub_pool.as_ref();
    let Some(lb) = &mut s.preview else { return };
    lb.scrubber.scene_scrub_frac = None;
    lb.scrubber.hover_frac = Some(frac.clamp(0.0, 1.0));
    lb.scrubber.hover_secs = Some(secs);
    lb.scrubber.hover_window_x = None;
    if let Some(pool) = pool {
        lb.scrubber.update_target(pool, secs, dur, waker);
    }
}

/// Sets a one-shot scrub fraction for headless snapshot scenes (`video-preview-scrub`).
pub(crate) fn set_scene_scrub(s: &mut State, frac: f32) {
    if let Some(lb) = &mut s.preview {
        lb.scrubber.scene_scrub_frac = Some(frac.clamp(0.0, 1.0));
    }
}

/// Floating thumbnail + timestamp card rendered above the video timeline bar.
pub(super) fn popover(k: &Kit, sc: &VideoScrubber, window: [f32; 2]) -> Option<rune::El> {
    let secs = sc.hover_secs?;
    let time_txt = format_media_time(secs);
    let bottom = EDGE + 28.0 + 8.0;
    let anchor_x = sc.hover_window_x.unwrap_or_else(|| {
        let (track_left, track_w) = sc.track_rect.unwrap_or_else(|| {
            let bar_left = (window[0] - MEDIA_BAR_W) / 2.0;
            (bar_left + 72.0, 180.0)
        });
        track_left + sc.hover_frac.unwrap_or(0.5) * track_w
    });

    if let Some((pixels, [pw, ph])) = &sc.shown_thumb {
        let aspect = (*pw as f32).max(1.0) / (*ph as f32).max(1.0);
        let (mut tw, mut th) = (SCRUB_SHOW_MAX_W, SCRUB_SHOW_MAX_W / aspect);
        if th > SCRUB_SHOW_MAX_H {
            th = SCRUB_SHOW_MAX_H;
            tw = th * aspect;
        }
        let card_w = tw + SCRUB_CARD_PAD * 2.0;
        let x = (anchor_x - card_w / 2.0).clamp(EDGE, (window[0] - EDGE - card_w).max(EDGE));
        let inner = col()
            .key("preview-media-scrub-tip")
            .padding(SCRUB_CARD_PAD)
            .gap(4.0)
            .items_center()
            .on_background_press(|_: &mut State| {})
            .child(
                el().key("preview-media-scrub-thumb")
                    .size(tw, th)
                    .radius(6.0)
                    .clip_rounded(6.0)
                    .pixels(pixels),
            )
            .child(
                text(time_txt)
                    .font(k.ty.text_xsmall.features("'tnum' 1"))
                    .color(k.c.text_base)
                    .align(Align::Center),
            );
        Some(ui::popup_surface(k, inner).pin(Some(x), None, None, Some(bottom)))
    } else {
        let card_w = if sc.is_pending() { 76.0 } else { 58.0 };
        let x = (anchor_x - card_w / 2.0).clamp(EDGE, (window[0] - EDGE - card_w).max(EDGE));
        let mut inner = row()
            .key("preview-media-scrub-tip")
            .h(26.0)
            .px(10.0)
            .gap(6.0)
            .center()
            .on_background_press(|_: &mut State| {});
        if sc.is_pending() {
            inner = inner.child(Spinner::new().size(12.0).color(k.c.text_muted).build(k));
        }
        inner = inner.child(
            text(time_txt)
                .font(k.ty.text_xsmall.features("'tnum' 1"))
                .color(k.c.text_base)
                .align(Align::Center),
        );
        Some(ui::popup_surface(k, inner).pin(Some(x), None, None, Some(bottom)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantizes_timestamps_for_short_and_long_videos() {
        let short = quantize_timestamp(0.62, 2.0);
        assert!((short.as_secs_f64() - 0.5).abs() < 0.01, "{short:?}");
        let long = quantize_timestamp(123.4, 3600.0);
        assert!((long.as_secs_f64() - 125.0).abs() < 0.01, "{long:?}");
        let end = quantize_timestamp(5000.0, 10.0);
        assert!(end.as_secs_f64() <= 10.0, "{end:?}");
        assert_eq!(quantize_timestamp(f64::NAN, 10.0).as_secs_f64(), 0.0);
    }

    #[test]
    fn scrub_pool_decodes_caches_cancels_and_evicts_clip_mp4() {
        let dir = std::env::temp_dir().join(format!("oe-scrub-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let clip_path = dir.join("clip.mp4");
        std::fs::write(&clip_path, include_bytes!("../../tests/data/clip.mp4")).unwrap();

        let pool = ScrubPool::new();
        let id = ThumbnailAssetId::new(1);
        let scope = StripScopeId::new(1);
        pool.register(id, clip_path, Some((320, 240)));

        let pts = quantize_timestamp(0.5, 2.0);
        let handle = pool.request(id, pts, scope, None);
        handle.wait();
        if cfg!(any(windows, target_os = "macos")) {
            let slot = handle.slot(0).expect("slot 0");
            assert!(slot.is_ready(), "expected ready thumbnail on Windows/macOS: {slot:?}");
            assert!(pool.get_cached(id, pts).is_some(), "repeat bucket must hit LRU cache");
            assert!(pool.pool.stats().cache.resident_memory.total_bytes() <= SCRUB_CACHE_BYTES);
        }

        // Advancing scope cancels queued/stale work cleanly.
        pool.cancel_scope(scope);
        assert!(handle.is_cancelled());

        // Evicting asset clears cache entries.
        pool.unregister(id);
        assert!(pool.get_cached(id, pts).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn headless_runtime_hover_shows_scrub_popover_and_clears_on_leave_or_outside_release() {
        let dir = std::env::temp_dir().join(format!("oe-scrub-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("clip.mp4"), include_bytes!("../../tests/data/clip.mp4")).unwrap();

        let mut s = crate::init();
        s.panes[0] = crate::model::Pane::new(crate::model::Location::Local(dir.clone()));
        crate::load(&mut s, 0);
        s.panes[0].cursor = Some("clip.mp4".into());
        s.panes[0].selected = ["clip.mp4".to_string()].into();
        s.previews.start(rune::ImageCache::new(Arc::new(|| {})));
        s.waker = Some(Arc::new(|| {}));
        assert!(super::super::open(&mut s, 0));

        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut info_ready = false;
        while std::time::Instant::now() < deadline {
            rt.update(|s, tx| {
                crate::poll_wait(s, 0.0, tx, std::time::Duration::from_millis(20));
                if let Some(lb) = &s.preview {
                    info_ready = lb.media_info.is_some();
                }
            });
            rt.frame(1.0 / 60.0);
            if info_ready {
                break;
            }
        }
        assert!(info_ready, "expected video media_info to finish probing");

        let wrap = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some("preview-media-seek-wrap"))
            .expect("preview-media-seek-wrap must render")
            .target;

        // Real pointer move onto the slider wrapper (verifies Slider does not swallow hover).
        let hx = wrap[0] + wrap[2] * 0.5;
        let hy = wrap[1] + wrap[3] * 0.5;
        rt.pointer_move(hx, hy);
        let scrub_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut thumb_ready = false;
        while std::time::Instant::now() < scrub_deadline {
            rt.update(|s, _| {
                if let Some(lb) = &mut s.preview {
                    lb.scrubber.poll();
                    thumb_ready = lb.scrubber.shown_thumb.is_some()
                        && lb.scrubber.hover_secs.is_some();
                }
            });
            rt.frame(1.0 / 60.0);
            if thumb_ready || !cfg!(any(windows, target_os = "macos")) {
                break;
            }
        }

        let hover_secs = {
            let mut v = None;
            rt.update(|s, _| v = s.preview.as_ref().and_then(|lb| lb.scrubber.hover_secs));
            v
        };
        assert!(
            hover_secs.is_some(),
            "hovering over preview-media-seek-wrap must trigger scrub preview (Slider must not swallow hover)"
        );

        let els = rt.elements();
        assert!(
            els.iter().any(|e| !e.exiting && e.key.as_deref() == Some("preview-media-scrub-tip")),
            "preview-media-scrub-tip must render while hovered"
        );
        if cfg!(any(windows, target_os = "macos")) {
            assert!(
                thumb_ready,
                "expected decoded scrub thumbnail on Windows/macOS"
            );
            assert!(
                els.iter().any(|e| !e.exiting && e.key.as_deref() == Some("preview-media-scrub-thumb")),
                "preview-media-scrub-thumb must render on Windows/macOS"
            );
        }

        // Moving away clears the floating popover cleanly.
        rt.pointer_move(10.0, 10.0);
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        assert!(
            !rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("preview-media-scrub-tip")),
            "preview-media-scrub-tip must disappear after pointer leaves slider"
        );

        // Dragging and releasing outside the slider also clears the floating popover cleanly.
        rt.update(|s, _| {
            on_drag(s, 0.8, false);
        });
        for _ in 0..2 {
            rt.frame(1.0 / 60.0);
        }
        assert!(
            rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("preview-media-scrub-tip")),
            "preview-media-scrub-tip must render while dragging"
        );
        rt.update(|s, _| {
            on_drag(s, 0.8, true);
        });
        for _ in 0..2 {
            rt.frame(1.0 / 60.0);
        }
        assert!(
            !rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("preview-media-scrub-tip")),
            "preview-media-scrub-tip must clear when drag ends outside slider"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
