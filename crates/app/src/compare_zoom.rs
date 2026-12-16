//! Synchronized zoom and pan state for the Compare Files image viewer (`R2.7`).
//!
//! Wraps [`rune_kit::ImageZoom`] to share zoom/pan across side-by-side and swipe image
//! comparisons while differentiating discrete notched mouse wheels (`WheelEvent::notch` /
//! `!precise` / `ticks.is_some()`) from continuous trackpad scrolls (`precise && !notch`) and
//! pinch/Ctrl+Wheel magnify gestures (`MagnifyEvent`).

use std::cell::Cell;

use rune::{Drag, MagnifyEvent, Phase, Tx, WheelEvent};
use rune_kit::ImageZoom;

/// Discrete zoom multiplier per mouse-wheel notch (matches Chromium's `1.2^ticks`).
const NOTCH_ZOOM_BASE: f32 = 1.2;

/// Input device classification inferred from the most recent wheel or magnify gesture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WheelInputKind {
    #[default]
    None,
    MouseWheel,
    Trackpad,
    TouchPan,
    Pinch,
}

/// Synchronized image comparison zoom/pan state shared by Left/Right panes and Swipe view.
pub struct CompareImageViewState {
    pub zoom: ImageZoom,
    fit_scale: Cell<f32>,
    pub last_wheel_kind: WheelInputKind,
    dragging_pan: bool,
    last_drag_xy: [f32; 2],
}

impl Default for CompareImageViewState {
    fn default() -> Self {
        Self::new()
    }
}

impl CompareImageViewState {
    pub fn new() -> Self {
        Self {
            zoom: ImageZoom::new(),
            fit_scale: Cell::new(1.0),
            last_wheel_kind: WheelInputKind::None,
            dragging_pan: false,
            last_drag_xy: [0.0, 0.0],
        }
    }

    /// Last measured fit scale relative to natural image size.
    #[allow(dead_code)]
    pub fn fit_scale(&self) -> f32 {
        self.fit_scale.get()
    }

    /// Classifies a [`WheelEvent`] into discrete mouse wheel, continuous trackpad, or touch pan.
    pub fn classify_wheel(e: &WheelEvent) -> WheelInputKind {
        if e.touch {
            WheelInputKind::TouchPan
        } else if e.notch || !e.precise || e.ticks.is_some() || e.ticks_x.is_some() {
            WheelInputKind::MouseWheel
        } else {
            WheelInputKind::Trackpad
        }
    }

    /// Measures the image comparison viewport and updates `fit_scale` alongside `ImageZoom` bounds.
    pub fn measure(&self, pane: [f32; 2], inset: [f32; 4], natural: [f32; 2]) -> ([f32; 4], [f32; 2]) {
        let (rect, fitted) = self.zoom.measure_in(pane, inset, natural);
        let nw = natural[0].max(1.0);
        self.fit_scale.set((fitted[0] / nw).clamp(0.001, 1.0));
        (rect, fitted)
    }

    /// Handles a [`WheelEvent`] over an image comparison surface.
    ///
    /// - Discrete notched mouse wheels (`MouseWheel`) zoom in/out in crisp `1.2^ticks` steps
    ///   about `[e.x, e.y]` (or pan horizontally when `Shift` is held without `Ctrl`/`Cmd` while
    ///   zoomed).
    /// - Continuous trackpad / touch gestures (`Trackpad` / `TouchPan`) zoom smoothly when
    ///   `Ctrl`/`Cmd` is held, and pan smoothly via [`ImageZoom::pan_by`] otherwise.
    pub fn on_wheel(&mut self, e: WheelEvent, tx: &mut Tx) -> bool {
        if !e.dx.is_finite() || !e.dy.is_finite() || !e.x.is_finite() || !e.y.is_finite() {
            tx.live_only();
            return true;
        }
        let kind = Self::classify_wheel(&e);
        self.last_wheel_kind = kind;

        let ctrl_zoom = (e.mods.ctrl || e.mods.cmd) && !e.mods.alt;
        match kind {
            WheelInputKind::MouseWheel => {
                if !ctrl_zoom && e.mods.shift && self.is_zoomed() {
                    let dx = if e.dx.abs() > 0.0 { e.dx } else { e.unrouted_dy.unwrap_or(e.dy) };
                    self.zoom.pan_by([dx, 0.0], tx);
                    return true;
                }
                if !ctrl_zoom
                    && self.is_zoomed()
                    && e.ticks.unwrap_or(0.0) == 0.0
                    && let Some(lines_x) = e.ticks_x
                    && lines_x != 0.0
                    && lines_x.is_finite()
                {
                    let dx = if e.dx.abs() > 0.0 { e.dx } else { lines_x * 40.0 };
                    self.zoom.pan_by([dx, 0.0], tx);
                    return true;
                }
                let notches = e.ticks.unwrap_or_else(|| {
                    let dy = e.unrouted_dy.unwrap_or(e.dy);
                    if dy > 0.0 {
                        1.0
                    } else if dy < 0.0 {
                        -1.0
                    } else {
                        0.0
                    }
                });
                if notches == 0.0 || !notches.is_finite() {
                    tx.live_only();
                    return true;
                }
                let factor = NOTCH_ZOOM_BASE.powf(notches.clamp(-12.0, 12.0));
                let target = self.zoom.scale() * factor;
                self.zoom.zoom_at(target, [e.x, e.y], tx);
                true
            }
            WheelInputKind::Trackpad | WheelInputKind::TouchPan => {
                if ctrl_zoom {
                    self.zoom.wheel(e, tx)
                } else {
                    self.zoom.pan_by([e.dx, e.dy], tx);
                    true
                }
            }
            WheelInputKind::None | WheelInputKind::Pinch => true,
        }
    }

    /// Handles a pinch or `Ctrl+Wheel` [`MagnifyEvent`] via [`ImageZoom::zoom_at`].
    pub fn on_magnify(&mut self, e: MagnifyEvent, tx: &mut Tx) -> bool {
        if !e.delta.is_finite() || !e.x.is_finite() || !e.y.is_finite() {
            tx.live_only();
            return true;
        }
        self.last_wheel_kind = if e.wheel {
            if e.ticks.is_some() {
                WheelInputKind::MouseWheel
            } else {
                WheelInputKind::Trackpad
            }
        } else {
            WheelInputKind::Pinch
        };
        let factor = (1.0 + e.delta).clamp(0.1, 10.0);
        let target = self.zoom.scale() * factor;
        self.zoom.zoom_at(target, [e.x, e.y], tx);
        true
    }

    /// Handles direct pointer drag-to-pan on a compared image using incremental [`Drag`] deltas.
    pub fn on_drag(&mut self, d: &Drag, tx: &mut Tx) -> bool {
        match d.phase {
            Phase::Down => {
                if self.is_zoomed() {
                    self.dragging_pan = true;
                    self.last_drag_xy = [d.dx, d.dy];
                    tx.live_only();
                } else {
                    self.dragging_pan = false;
                    self.last_drag_xy = [0.0, 0.0];
                }
            }
            Phase::Move => {
                if self.dragging_pan {
                    let step = [d.dx - self.last_drag_xy[0], d.dy - self.last_drag_xy[1]];
                    self.last_drag_xy = [d.dx, d.dy];
                    if step[0] != 0.0 || step[1] != 0.0 {
                        self.zoom.pan_by(step, tx);
                    } else {
                        tx.live_only();
                    }
                }
            }
            Phase::Up => {
                if self.dragging_pan && !d.cancelled() {
                    let step = [d.dx - self.last_drag_xy[0], d.dy - self.last_drag_xy[1]];
                    if step[0] != 0.0 || step[1] != 0.0 {
                        self.zoom.pan_by(step, tx);
                    }
                }
                self.dragging_pan = false;
                self.last_drag_xy = [0.0, 0.0];
            }
        }
        self.is_zoomed() || self.dragging_pan
    }

    /// Directly pans by `(dx, dy)` points, clamped to viewport bounds.
    #[allow(dead_code)]
    pub fn pan_by(&mut self, dx: f32, dy: f32, tx: &mut Tx) {
        self.zoom.pan_by([dx, dy], tx);
    }

    /// Resets zoom and pan state immediately back to fit.
    pub fn reset(&mut self) {
        self.zoom.reset();
        self.fit_scale.set(1.0);
        self.last_wheel_kind = WheelInputKind::None;
        self.dragging_pan = false;
        self.last_drag_xy = [0.0, 0.0];
    }

    /// Smoothly fits back to `1.0` scale and `[0.0, 0.0]` pan.
    pub fn fit(&mut self, tx: &mut Tx) {
        self.zoom.fit(tx);
    }

    /// Steps zoom in by one preset step (`sqrt(2)`).
    pub fn zoom_in(&mut self, tx: &mut Tx) {
        self.zoom.zoom_in(tx);
    }

    /// Steps zoom out by one preset step (`1 / sqrt(2)`).
    #[allow(dead_code)]
    pub fn zoom_out(&mut self, tx: &mut Tx) {
        self.zoom.zoom_out(tx);
    }

    /// Zooms to 100% natural pixel size about viewport center.
    #[allow(dead_code)]
    pub fn actual_size(&mut self, tx: &mut Tx) {
        self.zoom.actual_size(tx);
    }

    /// Displayed zoom percentage relative to the image's natural size.
    pub fn zoom_percent(&self) -> u32 {
        let level = self.zoom.level();
        if level > 0 {
            level
        } else {
            (self.zoom.scale() * self.fit_scale.get().max(0.001) * 100.0).round() as u32
        }
    }

    /// Whether the view is currently zoomed past fit (`scale > 1.0`).
    pub fn is_zoomed(&self) -> bool {
        self.zoom.zoomed()
    }

    /// Whether a pointer drag-pan is currently active.
    pub fn dragging(&self) -> bool {
        self.dragging_pan || self.zoom.dragging()
    }

    /// Advances any active zoom glide spring on frame `now`.
    pub fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        self.zoom.poll(now, tx)
    }
}

#[cfg(test)]
mod tests {
    use rune::{Cx, El, Env, Mods, Runtime, el};

    use super::*;

    fn setup_state() -> CompareImageViewState {
        let s = CompareImageViewState::new();
        s.zoom.set_reduced_motion(true);
        s.measure([440.0, 440.0], [0.0; 4], [1600.0, 1200.0]);
        s
    }

    #[test]
    fn differentiates_mouse_wheel_from_trackpad_and_zooms_vs_pans() {
        let mut s = setup_state();
        let mut tx = Tx::default();
        let center = [220.0, 220.0];

        assert_eq!(s.last_wheel_kind, WheelInputKind::None);
        assert!(!s.is_zoomed());

        // Notched mouse wheel zooms in cleanly without requiring Ctrl.
        let mouse_notch = WheelEvent::new(0.0, 120.0)
            .at(center[0], center[1])
            .notch(true)
            .precise(false)
            .ticks(Some(2.0));
        assert_eq!(CompareImageViewState::classify_wheel(&mouse_notch), WheelInputKind::MouseWheel);
        assert!(s.on_wheel(mouse_notch, &mut tx));
        assert_eq!(s.last_wheel_kind, WheelInputKind::MouseWheel);
        let zoomed_scale = s.zoom.scale();
        assert!(zoomed_scale > 1.4, "expected notched mouse wheel to zoom in, got {zoomed_scale}");
        assert!(s.is_zoomed());
        assert!(s.zoom_percent() > 25);

        // Precise trackpad scroll (non-notched, no Ctrl) classifies as Trackpad and pans without changing zoom scale.
        let trackpad = WheelEvent::new(32.0, -18.0)
            .at(center[0], center[1])
            .precise(true)
            .notch(false);
        assert_eq!(CompareImageViewState::classify_wheel(&trackpad), WheelInputKind::Trackpad);
        let before_pan = s.zoom.offset();
        assert!(s.on_wheel(trackpad, &mut tx));
        assert_eq!(s.last_wheel_kind, WheelInputKind::Trackpad);
        assert!((s.zoom.scale() - zoomed_scale).abs() < 1e-5, "trackpad pan must keep zoom ratio");
        let after_pan = s.zoom.offset();
        assert_ne!(after_pan, before_pan, "trackpad scroll must update pan offset while zoomed");

        // Ctrl + notched wheel classifies as MouseWheel and zooms further.
        let ctrl_wheel = WheelEvent::new(0.0, 120.0)
            .at(center[0], center[1])
            .mods(Mods { ctrl: true, ..Mods::default() })
            .notch(true)
            .ticks(Some(1.0));
        assert!(s.on_wheel(ctrl_wheel, &mut tx));
        assert_eq!(s.last_wheel_kind, WheelInputKind::MouseWheel);
        assert!(s.zoom.scale() > zoomed_scale);

        // Reset restores scale 1.0, zero offset, and cleared wheel kind.
        s.reset();
        assert!(!s.is_zoomed());
        assert_eq!(s.zoom.scale(), 1.0);
        assert_eq!(s.zoom.offset(), [0.0, 0.0]);
        assert_eq!(s.last_wheel_kind, WheelInputKind::None);
    }

    #[test]
    fn magnify_and_runtime_drag_pan_update_zoom_and_offset() {
        let mut s = setup_state();
        let mut tx = Tx::default();

        // Pinch magnify zooms about pointer.
        let pinch = MagnifyEvent::new(0.8).at(260.0, 180.0);
        assert!(s.on_magnify(pinch, &mut tx));
        assert_eq!(s.last_wheel_kind, WheelInputKind::Pinch);
        assert!(s.zoom.scale() > 1.7);
        assert!(s.is_zoomed());

        // Direct pan_by moves offset and updates live pan.
        let before = s.zoom.offset();
        s.pan_by(-24.0, 16.0, &mut tx);
        assert_ne!(s.zoom.offset(), before);
        assert_eq!(s.zoom.pan_live().get(), s.zoom.offset());

        // Full Rune Runtime drag gesture driving `on_drag`, `on_wheel`, and `on_magnify`.
        fn view(_: &CompareImageViewState, _: &mut Cx<CompareImageViewState>) -> El {
            el().size(440.0, 440.0)
                .on_wheel(|st: &mut CompareImageViewState, ev, tx| st.on_wheel(ev, tx))
                .on_magnify(|st: &mut CompareImageViewState, ev, tx| st.on_magnify(ev, tx))
                .on_drag(|st: &mut CompareImageViewState, d, tx| {
                    let _ = st.on_drag(d, tx);
                })
        }

        let mut rt = Runtime::new(setup_state(), view, (440.0, 440.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.magnify_event(MagnifyEvent::new(1.0).at(220.0, 220.0));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.is_zoomed());
        let pre_drag = rt.state.zoom.offset();

        rt.pointer_down(220.0, 220.0);
        rt.pointer_move(180.0, 250.0);
        rt.frame(2.0 / 60.0);
        assert!(rt.state.dragging());
        let mid_drag = rt.state.zoom.offset();
        assert_ne!(mid_drag, pre_drag, "drag move must pan zoomed image");

        rt.pointer_up(180.0, 250.0);
        rt.frame(3.0 / 60.0);
        assert!(!rt.state.dragging());

        // Resetting back to fit disables drag-pan when unzoomed.
        rt.state.reset();
        rt.pointer_down(220.0, 220.0);
        rt.pointer_move(180.0, 250.0);
        assert!(!rt.state.dragging(), "unzoomed drag must not enter pan mode");
        rt.pointer_up(180.0, 250.0);
    }

    #[test]
    fn horizontal_notched_wheel_tilt_pans_horizontally_when_zoomed() {
        let mut s = setup_state();
        let mut tx = Tx::default();
        let center = [220.0, 220.0];

        // Zoom in first.
        assert!(s.on_wheel(
            WheelEvent::new(0.0, 120.0)
                .at(center[0], center[1])
                .notch(true)
                .ticks(Some(2.0)),
            &mut tx,
        ));
        assert!(s.is_zoomed());
        let scale_before = s.zoom.scale();
        let offset_before = s.zoom.offset();

        // Horizontal wheel tilt (`ticks == Some(0.0)`, `ticks_x: Some(2.0)`) pans horizontally without zooming.
        let tilt = WheelEvent::new(80.0, 0.0)
            .at(center[0], center[1])
            .notch(true)
            .precise(false)
            .ticks(Some(0.0))
            .ticks_x(Some(2.0));
        assert!(s.on_wheel(tilt, &mut tx));
        assert!((s.zoom.scale() - scale_before).abs() < 1e-5, "horizontal tilt must keep zoom ratio");
        let offset_after = s.zoom.offset();
        assert_ne!(offset_after[0], offset_before[0], "horizontal tilt must pan horizontally");
        assert_eq!(offset_after[1], offset_before[1], "horizontal tilt must not pan vertically");
    }
}
