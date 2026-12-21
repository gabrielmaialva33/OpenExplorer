//! Explorer-style fluid animations inspired by GPU-accelerated Explorer views:
//! - Gliding hover highlight (80 ms ease-out cubic)
//! - Clipboard Copy/Cut icon wiggle (360 ms period, per-item staggered phase)
//! - Smooth Ctrl+wheel / pinch list zoom (180 ms ease-out cubic)
//! - Smooth selection & tree chevron transitions

use std::collections::HashMap;

use rune::{Anim, Curve, Easing, Spring};

/// Default file list row height (points), matching `crate::ROW_H`.
pub const ROW_H_DEFAULT: f32 = crate::ROW_H;
/// Minimum zoomed-out row height (compact view).
pub const ROW_H_MIN: f32 = 18.0;
/// Maximum zoomed-in row height (large icon/row view).
pub const ROW_H_MAX: f32 = 56.0;
/// Step size per Ctrl+wheel notch (points).
pub const ZOOM_STEP: f32 = 3.0;
/// Details' row heights at the stops of the view popover's Size slider, smallest first; the
/// second is the default. Ctrl+wheel still zooms anywhere between them.
pub const DETAILS_STOPS: [f32; 5] = [ROW_H_MIN, ROW_H_DEFAULT, 30.0, 40.0, ROW_H_MAX];

/// The stop of [`DETAILS_STOPS`] nearest row height `h`.
pub fn details_stop(h: f32) -> usize {
    (0..DETAILS_STOPS.len()).min_by(|&a, &b| (DETAILS_STOPS[a] - h).abs().total_cmp(&(DETAILS_STOPS[b] - h).abs())).unwrap_or(1)
}

/// Hover highlight glide duration (80 ms, matching Explorer GPU mod).
pub const HOVER_DURATION: f32 = 0.080;
/// Zoom, sort reorder & keyboard selection glide duration (180 ms, matching Explorer GPU mod).
pub const ZOOM_DURATION: f64 = 0.180;
/// Lasso / marquee fade-out duration on release (140 ms).
pub const LASSO_FADE_DURATION: f64 = 0.140;
/// Clipboard icon wiggle full oscillation period (360 ms = 2 × 180 ms).
pub const WIGGLE_PERIOD: f64 = 0.360;
/// How long the wiggle runs after a pick-up: three swings past the longest start delay. It
/// then rests, so a copy left picked up doesn't keep the window redrawing.
pub const WIGGLE_TOTAL: f64 = 3.0 * WIGGLE_PERIOD + 0.120;
/// SharedAxis transition duration for Miller columns (260 ms, matching Explorer GPU mod).
pub const MILLER_TRANSITION_SECS: f32 = 0.26;
/// Slightly quicker exit curve for closing Miller columns (220 ms).
pub const MILLER_EXIT_SECS: f32 = 0.22;
/// Inline Details folder expand/collapse glide duration (180 ms, Material 3 Emphasized).
pub const EXPAND_ANIM_SECS: f64 = 0.180;

/// 37-stop monotonic piecewise approximation of the 2-segment Material 3 Emphasized cubic Bézier
/// (`M 0,0 C 0.05,0, 0.133333,0.06, 0.166666,0.4 C 0.208333,0.82, 0.25,1, 1,1`) for Rune's
/// native 240 Hz GPU compositor (`Easing::Piecewise`).
pub const M3_EMPHASIZED_STOPS: [[f32; 2]; 37] = [
    [0.000000, 0.000000],
    [0.020000, 0.003194],
    [0.040000, 0.013001],
    [0.060000, 0.030212],
    [0.080000, 0.056254],
    [0.100000, 0.093480],
    [0.120000, 0.145953],
    [0.140000, 0.221619],
    [0.155000, 0.304506],
    [0.166666, 0.400000],
    [0.180000, 0.519818],
    [0.195000, 0.612463],
    [0.210000, 0.674490],
    [0.225000, 0.719313],
    [0.240000, 0.753776],
    [0.260000, 0.789538],
    [0.280000, 0.817622],
    [0.300000, 0.840469],
    [0.325000, 0.863811],
    [0.350000, 0.882935],
    [0.380000, 0.901805],
    [0.410000, 0.917338],
    [0.440000, 0.930316],
    [0.480000, 0.944555],
    [0.520000, 0.956075],
    [0.560000, 0.965473],
    [0.600000, 0.973172],
    [0.650000, 0.980870],
    [0.700000, 0.986838],
    [0.750000, 0.991400],
    [0.800000, 0.994801],
    [0.850000, 0.997228],
    [0.900000, 0.998829],
    [0.940000, 0.999594],
    [0.970000, 0.999901],
    [0.990000, 0.999989],
    [1.000000, 1.000000],
];

/// Material 3 Emphasized proportional GPU compositor curve (`Blend::Proportional`, `Velocity::Zero`,
/// zero overshoot on mid-flight reversals).
pub fn m3_emphasized_anim(duration: f32) -> Anim {
    Curve::tween_proportional(duration, Easing::Piecewise(&M3_EMPHASIZED_STOPS))
}

/// [`m3_emphasized_anim`] when `enabled`, else [`Anim::INSTANT`].
pub fn m3_emphasized_anim_if(enabled: bool, duration: f32) -> Anim {
    if enabled { m3_emphasized_anim(duration) } else { Anim::INSTANT }
}

/// Non-overlapping Material 3 SharedAxis GPU compositor transition (`dx`, `dy` points of travel,
/// zero springs). Outgoing fades `1 -> 0` over the first 35% of exit (`p: 1.0 -> 0.65`) and
/// incoming fades `0 -> 1` over the final 65% of entry (`p: 0.35 -> 1.0`).
pub fn shared_axis_transition(dx: f32, dy: f32) -> rune::Transition {
    rune::Transition {
        insertion: rune::Effect {
            opacity: 0.0,
            offset: rune::Vec2::new(dx, dy),
            offset_fraction: rune::Vec2::ZERO,
            opacity_window: (0.35, 1.0),
            ..rune::Effect::IDENTITY
        },
        removal: rune::Effect {
            opacity: 0.0,
            offset: rune::Vec2::new(-dx, -dy),
            offset_fraction: rune::Vec2::ZERO,
            opacity_window: (0.65, 1.0),
            ..rune::Effect::IDENTITY
        },
        pop_layout: true,
        springs: rune::SpringPair::NONE,
    }
}

#[inline]
fn cubic_bezier_1d(u: f32, p0: f32, p1: f32, p2: f32, p3: f32) -> f32 {
    let iu = 1.0 - u;
    iu * iu * iu * p0 + 3.0 * iu * iu * u * p1 + 3.0 * iu * u * u * p2 + u * u * u * p3
}

/// Exact 2-segment Material 3 Emphasized cubic Bézier solver
/// (`M 0,0 C 0.05,0, 0.133333,0.06, 0.166666,0.4 C 0.208333,0.82, 0.25,1, 1,1`)
/// using 24-step bisection on `x(u) = t`.
pub fn m3_emphasized(t: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let (xs, ys) = if t < 0.166666 {
        ([0.0_f32, 0.05, 0.133333, 0.166666], [0.0_f32, 0.0, 0.06, 0.4])
    } else {
        ([0.166666_f32, 0.208333, 0.25, 1.0], [0.4_f32, 0.82, 1.0, 1.0])
    };
    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    for _ in 0..24 {
        let mid = 0.5 * (lo + hi);
        if cubic_bezier_1d(mid, xs[0], xs[1], xs[2], xs[3]) < t {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    cubic_bezier_1d(0.5 * (lo + hi), ys[0], ys[1], ys[2], ys[3]).clamp(0.0, 1.0)
}

/// Standard cubic ease-out: `1 - (1 - t)^3`.
#[inline]
pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    1.0 - inv * inv * inv
}

/// Ease-out cubic compositor tween (`(0.215, 0.61, 0.355, 1.0)`), zero spring.
pub fn ease_out_curve(secs: f32) -> Anim {
    Anim::new(Curve::tween(secs, Easing::cubic(0.215, 0.61, 0.355, 1.0)))
}

/// 80 ms ease-out cubic curve for the gliding hover highlight and hover fades.
pub fn hover_curve() -> Anim {
    ease_out_curve(HOVER_DURATION)
}

/// Crisp, non-bouncy spring for selection highlights and tree chevron rotation.
pub fn ui_spring() -> Spring {
    Spring::new(0.16, 0.0)
}

/// Deterministic FNV-1a hash of an entry id for per-item wiggle phase staggering.
fn stable_hash(id: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in id.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Maximum wiggle angle in degrees for an icon of `icon_size` points:
/// keeps small icons legible (~8°) without swinging large icons wildly (down to 1.2°).
#[inline]
pub fn wiggle_amplitude_deg(icon_size: f32) -> f32 {
    (192.0 / icon_size.max(1.0)).clamp(1.2, 8.0)
}

/// Clipboard Copy/Cut icon rotation in radians at `elapsed_secs` since pickup,
/// with a stable per-item 0..120 ms start delay so multiple selected items wiggle organically.
pub fn wiggle_radians(icon_size: f32, elapsed_secs: f64, id: &str) -> f32 {
    let delay_secs = (stable_hash(id) % 121) as f64 * 0.001;
    if elapsed_secs <= delay_secs || elapsed_secs >= delay_secs + 3.0 * WIGGLE_PERIOD {
        return 0.0;
    }
    let amp = wiggle_amplitude_deg(icon_size);
    let phase = ((elapsed_secs - delay_secs) % WIGGLE_PERIOD) * (std::f64::consts::TAU / WIGGLE_PERIOD);
    (amp * phase.sin() as f32).to_radians()
}

/// Per-pane smooth list zoom state (row height, icon size, font size).
#[derive(Clone, Copy, Debug)]
pub struct ZoomState {
    pub target: f32,
    pub current: f32,
    from: f32,
    started: f64,
    animating: bool,
}

impl Default for ZoomState {
    fn default() -> Self {
        Self {
            target: ROW_H_DEFAULT,
            current: ROW_H_DEFAULT,
            from: ROW_H_DEFAULT,
            started: 0.0,
            animating: false,
        }
    }
}

impl ZoomState {
    /// Adjust zoom by `delta_steps` (positive zooms in, negative zooms out).
    /// Retargets seamlessly from the current in-flight height.
    pub fn step_by(&mut self, delta_steps: f32, now: f64, animate: bool) -> bool {
        let next = (self.target + delta_steps * ZOOM_STEP).clamp(ROW_H_MIN, ROW_H_MAX);
        self.set_target(next, now, animate)
    }

    /// Adjust zoom multiplicatively (for trackpad pinch gestures).
    pub fn scale_by(&mut self, factor: f32, now: f64, animate: bool) -> bool {
        if !factor.is_finite() || factor <= 0.0 {
            return false;
        }
        let next = (self.target * factor).clamp(ROW_H_MIN, ROW_H_MAX);
        self.set_target(next, now, animate)
    }

    /// Reset zoom back to the default row height.
    pub fn reset(&mut self, now: f64, animate: bool) -> bool {
        self.set_target(ROW_H_DEFAULT, now, animate)
    }

    /// Zooms to row height `h` (kept within [`ROW_H_MIN`]..=[`ROW_H_MAX`]), gliding there when
    /// `animate`. True when the target moved.
    pub fn set_row_height(&mut self, h: f32, now: f64, animate: bool) -> bool {
        self.set_target(h.clamp(ROW_H_MIN, ROW_H_MAX), now, animate)
    }

    fn set_target(&mut self, next: f32, now: f64, animate: bool) -> bool {
        if (next - self.target).abs() < 0.05 && !self.animating {
            return false;
        }
        if self.animating {
            self.tick(now);
        }
        self.target = next;
        if !animate || (self.target - self.current).abs() < 0.05 {
            self.current = self.target;
            self.from = self.target;
            self.animating = false;
            return true;
        }
        self.from = self.current;
        self.started = now;
        self.animating = true;
        true
    }

    /// Advance the zoom animation to `now`. Returns `true` if `current` changed.
    pub fn tick(&mut self, now: f64) -> bool {
        if !self.animating {
            return false;
        }
        let elapsed = (now - self.started).max(0.0);
        let progress = (elapsed / ZOOM_DURATION).clamp(0.0, 1.0) as f32;
        let eased = ease_out_cubic(progress);
        let next = self.from + (self.target - self.from) * eased;
        let moved = (next - self.current).abs() > 1e-4 || progress >= 1.0;
        if progress >= 1.0 {
            self.current = self.target;
            self.animating = false;
        } else {
            self.current = next;
        }
        moved
    }

    pub fn is_animating(&self) -> bool {
        self.animating
    }

    /// Current presented row height in points.
    #[inline]
    pub fn row_height(&self) -> f32 {
        self.current
    }

    /// Current icon size in points: exact 16.0 at default row height, scaling smoothly up to 40.0.
    #[inline]
    pub fn icon_size(&self) -> f32 {
        if (self.current - ROW_H_DEFAULT).abs() < 0.01 {
            16.0
        } else {
            (16.0 + (self.current - ROW_H_DEFAULT) * 0.72).clamp(13.0, 40.0)
        }
    }

    /// Scales a base font size smoothly with the current zoom level.
    #[inline]
    pub fn font_size(&self, base: f32) -> f32 {
        if (self.current - ROW_H_DEFAULT).abs() < 0.01 {
            base
        } else {
            let factor = (1.0 + (self.current - ROW_H_DEFAULT) / 110.0).clamp(0.88, 1.32);
            (base * factor * 2.0).round() * 0.5
        }
    }

    /// Zoom percentage relative to default (100% at `ROW_H_DEFAULT`).
    #[inline]
    pub fn percent(&self) -> u32 {
        ((self.target / ROW_H_DEFAULT) * 100.0).round() as u32
    }
}

/// Cubic Hermite with zero arrival velocity (matching Explorer GPU mod's `SelectionAxis`).
/// Carries the in-flight tangent on rapid key repeats so holding ↑/↓ glides continuously
/// without stuttering or overshooting.
fn hermite_axis(from: f32, to: f32, tangent: f32, progress: f32) -> (f32, f32) {
    let delta = to - from;
    let tangent = if delta >= 0.0 {
        tangent.clamp(0.0, 3.0 * delta)
    } else {
        tangent.clamp(3.0 * delta, 0.0)
    };
    let t = progress.clamp(0.0, 1.0);
    let t2 = t * t;
    let pos = from + delta * (3.0 * t2 - 2.0 * t2 * t) + tangent * (t - 2.0 * t2 + t2 * t);
    let vel = delta * (6.0 * t - 6.0 * t2) + tangent * (1.0 - 4.0 * t + 3.0 * t2);
    (pos, vel)
}

/// Gliding keyboard selection highlight for a single pane.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyboardSel {
    active: bool,
    from_row: f32,
    to_row: usize,
    tangent: f32,
    started: f64,
    current_row: f32,
}

impl KeyboardSel {
    /// Start or retarget a glide from `from_row` to `to_row`.
    pub fn start(&mut self, from_row: usize, to_row: usize, now: f64) {
        if from_row == to_row && !self.active {
            return;
        }
        let (cur, vel) = if self.active {
            let p = ((now - self.started).max(0.0) / ZOOM_DURATION).clamp(0.0, 1.0) as f32;
            hermite_axis(self.from_row, self.to_row as f32, self.tangent, p)
        } else {
            (from_row as f32, 3.0 * (to_row as f32 - from_row as f32))
        };
        self.from_row = cur;
        self.to_row = to_row;
        self.tangent = vel;
        self.started = now;
        self.current_row = cur;
        self.active = true;
    }

    pub fn stop(&mut self) {
        self.active = false;
    }

    pub fn tick(&mut self, now: f64) -> bool {
        if !self.active {
            return false;
        }
        let p = ((now - self.started).max(0.0) / ZOOM_DURATION).clamp(0.0, 1.0) as f32;
        if p >= 1.0 {
            self.current_row = self.to_row as f32;
            self.active = false;
            return true;
        }
        self.current_row = hermite_axis(self.from_row, self.to_row as f32, self.tangent, p).0;
        true
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.active
    }

    #[inline]
    pub fn target_row(&self) -> usize {
        self.to_row
    }

    #[inline]
    pub fn presented_row(&self) -> f32 {
        self.current_row
    }
}

/// Fading marquee/lasso rectangle after the user releases the mouse button.
#[derive(Clone, Copy, Debug)]
pub struct LassoFade {
    pub pane: usize,
    pub rect: [f32; 4],
    pub started: f64,
}

impl LassoFade {
    /// Current opacity in `[0, 1]` at `now`.
    #[inline]
    pub fn opacity(&self, now: f64) -> f32 {
        let p = ((now - self.started).max(0.0) / LASSO_FADE_DURATION).clamp(0.0, 1.0) as f32;
        (1.0 - ease_out_cubic(p)).clamp(0.0, 1.0)
    }

    #[inline]
    pub fn done(&self, now: f64) -> bool {
        (now - self.started) >= LASSO_FADE_DURATION
    }
}

/// Smooth vertical slide of visible rows when re-sorting a folder.
#[derive(Clone, Debug, Default)]
pub struct RowReorder {
    offsets: HashMap<String, f32>,
    started: f64,
    progress: f32,
    active: bool,
}

impl RowReorder {
    pub fn start(&mut self, offsets: HashMap<String, f32>, now: f64) {
        if offsets.is_empty() {
            self.active = false;
            self.offsets.clear();
            return;
        }
        self.offsets = offsets;
        self.started = now;
        self.progress = 0.0;
        self.active = true;
    }

    pub fn clear(&mut self) {
        self.active = false;
        self.offsets.clear();
    }

    pub fn tick(&mut self, now: f64) -> bool {
        if !self.active {
            return false;
        }
        let p = ((now - self.started).max(0.0) / ZOOM_DURATION).clamp(0.0, 1.0) as f32;
        self.progress = ease_out_cubic(p);
        if p >= 1.0 {
            self.active = false;
            self.offsets.clear();
        }
        true
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Vertical pixel offset to apply to entry `id` during the reorder glide.
    #[inline]
    pub fn offset_px(&self, id: &str, row_h: f32) -> f32 {
        if !self.active {
            return 0.0;
        }
        self.offsets.get(id).copied().unwrap_or(0.0) * (1.0 - self.progress) * row_h
    }
}

/// Deterministic scalar tween evaluated on the Material 3 Emphasized curve (zero spring).
#[derive(Clone, Copy, Debug)]
pub struct ScalarTween {
    pub from: f32,
    pub to: f32,
    pub started_at: f64,
    pub duration: f64,
}

impl ScalarTween {
    pub fn new(from: f32, to: f32, started_at: f64, duration: f64) -> Self {
        Self { from, to, started_at, duration: duration.max(1e-6) }
    }

    #[inline]
    pub fn progress(&self, now: f64) -> f32 {
        let t = ((now - self.started_at).max(0.0) / self.duration).clamp(0.0, 1.0) as f32;
        m3_emphasized(t)
    }

    #[inline]
    pub fn value(&self, now: f64) -> f32 {
        if self.done(now) || (self.to - self.from).abs() < 0.05 {
            self.to
        } else {
            self.from + (self.to - self.from) * self.progress(now)
        }
    }

    #[inline]
    pub fn done(&self, now: f64) -> bool {
        (self.to - self.from).abs() < 0.05 || (now - self.started_at) >= self.duration
    }
}

/// Native-refresh horizontal scroll tween for Miller columns (cancelled on manual scroll).
#[derive(Clone, Copy, Debug)]
pub struct ScrollTween {
    pub tween: ScalarTween,
    pub last_applied_x: Option<f32>,
}

impl ScrollTween {
    pub fn new(from_x: f32, to_x: f32, now: f64, duration: f64) -> Self {
        Self {
            tween: ScalarTween::new(from_x, to_x, now, duration),
            last_applied_x: None,
        }
    }
}

/// Native-refresh glide for Details inline folder expansion & collapse (180 ms M3 Emphasized).
#[derive(Clone, Debug, Default)]
pub struct ExpandAnim {
    child_start: usize,
    child_end: usize,
    below_shift: f32,
    started: f64,
    progress: f32,
    active: bool,
}

impl ExpandAnim {
    /// Starts an expand reveal for rows `[child_start..child_end)` and shifts rows at `>= child_end`.
    pub fn start_expand(&mut self, child_start: usize, child_end: usize, row_h: f32, now: f64) {
        let inserted = child_end.saturating_sub(child_start);
        if inserted == 0 {
            self.clear();
            return;
        }
        self.child_start = child_start;
        self.child_end = child_end;
        self.below_shift = -(inserted as f32 * row_h).min(30.0);
        self.started = now;
        self.progress = 0.0;
        self.active = true;
    }

    /// Starts a collapse glide shifting rows at `>= after_parent` upward from `+shift -> 0`.
    pub fn start_collapse(&mut self, after_parent: usize, removed: usize, row_h: f32, now: f64) {
        if removed == 0 {
            self.clear();
            return;
        }
        self.child_start = after_parent;
        self.child_end = after_parent;
        self.below_shift = (removed as f32 * row_h).min(30.0);
        self.started = now;
        self.progress = 0.0;
        self.active = true;
    }

    pub fn clear(&mut self) {
        self.active = false;
        self.progress = 1.0;
    }

    pub fn tick(&mut self, now: f64) -> bool {
        if !self.active {
            return false;
        }
        let t = ((now - self.started).max(0.0) / EXPAND_ANIM_SECS).clamp(0.0, 1.0) as f32;
        self.progress = m3_emphasized(t);
        if t >= 1.0 {
            self.active = false;
            self.progress = 1.0;
        }
        true
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Key for `virtual_rows_version` so virtualized rows repaint cleanly each animation frame.
    #[inline]
    pub fn version_key(&self) -> u32 {
        if self.active { self.progress.to_bits() | 1 } else { 0 }
    }

    /// Returns `(offset_y, opacity_mul)` for flat Details row `row_idx`.
    #[inline]
    pub fn row_transform(&self, row_idx: usize) -> (f32, f32) {
        if !self.active {
            return (0.0, 1.0);
        }
        let rem = 1.0 - self.progress;
        if row_idx >= self.child_start && row_idx < self.child_end {
            (-14.0 * rem, self.progress)
        } else if row_idx >= self.child_end {
            (self.below_shift * rem, 1.0)
        } else {
            (0.0, 1.0)
        }
    }
}

/// Active header column drag-to-reorder state.
#[derive(Clone, Copy, Debug)]
pub struct ColDrag {
    pub pane: usize,
    pub col_id: usize,
    pub original_order: [usize; 4],
    pub start_x: f32,
    pub visual_dx: f32,
    pub moved: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ease_out_cubic_endpoints_and_monotonic() {
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        let mid = ease_out_cubic(0.5);
        assert!(mid > 0.5 && mid < 1.0);
    }

    #[test]
    fn m3_emphasized_endpoints_knee_and_strict_monotonicity() {
        assert_eq!(m3_emphasized(0.0), 0.0);
        assert_eq!(m3_emphasized(1.0), 1.0);
        assert!((m3_emphasized(0.166666) - 0.4).abs() < 1e-3, "knee at 0.166666 should be ~0.4");
        let mut prev = 0.0_f32;
        for i in 1..=100 {
            let t = i as f32 / 100.0;
            let y = m3_emphasized(t);
            assert!(y > prev, "strictly monotonic at t={t}: {y} <= {prev}");
            prev = y;
        }
    }

    #[test]
    fn m3_emphasized_stops_and_shared_axis_transition_contract() {
        assert_eq!(M3_EMPHASIZED_STOPS.len(), 37);
        assert_eq!(M3_EMPHASIZED_STOPS[0], [0.0, 0.0]);
        assert_eq!(M3_EMPHASIZED_STOPS[M3_EMPHASIZED_STOPS.len() - 1], [1.0, 1.0]);
        for i in 1..M3_EMPHASIZED_STOPS.len() {
            let [px, py] = M3_EMPHASIZED_STOPS[i - 1];
            let [x, y] = M3_EMPHASIZED_STOPS[i];
            assert!(x > px, "x must be strictly increasing at stop {i}: {x} <= {px}");
            assert!(y > py, "y must be strictly increasing at stop {i}: {y} <= {py}");
            let exact = m3_emphasized(x);
            assert!((y - exact).abs() < 1e-3, "stop {i} ({x}, {y}) drifted from exact {exact}");
        }

        assert_eq!(m3_emphasized_anim_if(false, MILLER_TRANSITION_SECS), Anim::INSTANT);
        assert_ne!(m3_emphasized_anim_if(true, MILLER_TRANSITION_SECS), Anim::INSTANT);

        let tr = shared_axis_transition(30.0, -12.0);
        assert_eq!(tr.insertion.opacity, 0.0);
        assert_eq!(tr.insertion.offset, rune::Vec2::new(30.0, -12.0));
        assert_eq!(tr.insertion.offset_fraction, rune::Vec2::ZERO);
        assert_eq!(tr.insertion.opacity_window, (0.35, 1.0));
        assert_eq!(tr.removal.opacity, 0.0);
        assert_eq!(tr.removal.offset, rune::Vec2::new(-30.0, 12.0));
        assert_eq!(tr.removal.offset_fraction, rune::Vec2::ZERO);
        assert_eq!(tr.removal.opacity_window, (0.65, 1.0));
        assert!(tr.pop_layout);
        assert_eq!(tr.springs, rune::SpringPair::NONE);
    }

    #[test]
    fn expand_anim_progresses_and_settles() {
        let mut ea = ExpandAnim::default();
        ea.start_expand(2, 5, 22.0, 1.0);
        assert!(ea.is_active());
        assert_ne!(ea.version_key(), 0);
        let (dy0, op0) = ea.row_transform(3);
        assert!((dy0 - (-14.0)).abs() < 1e-3);
        assert_eq!(op0, 0.0);
        let (below0, bop0) = ea.row_transform(5);
        assert!((below0 - (-30.0)).abs() < 1e-3);
        assert_eq!(bop0, 1.0);
        assert!(ea.tick(1.09));
        let (dym, opm) = ea.row_transform(3);
        assert!(dym > -14.0 && dym < 0.0);
        assert!(opm > 0.0 && opm < 1.0);
        assert!(ea.tick(1.20));
        assert!(!ea.is_active());
        assert_eq!(ea.version_key(), 0);
        assert_eq!(ea.row_transform(3), (0.0, 1.0));
        assert_eq!(ea.row_transform(5), (0.0, 1.0));
    }

    #[test]
    fn zoom_interpolates_and_settles() {
        let mut z = ZoomState::default();
        assert_eq!(z.row_height(), ROW_H_DEFAULT);
        assert_eq!(z.icon_size(), 16.0);
        assert!(z.step_by(2.0, 1.0, true));
        assert!(z.is_animating());
        assert_eq!(z.target, ROW_H_DEFAULT + 6.0);
        assert!(z.tick(1.09));
        assert!(z.row_height() > ROW_H_DEFAULT && z.row_height() < z.target);
        assert!(z.tick(1.20));
        assert!(!z.is_animating());
        assert_eq!(z.row_height(), z.target);
    }

    #[test]
    fn zoom_snaps_when_animation_disabled() {
        let mut z = ZoomState::default();
        assert!(z.step_by(1.0, 0.0, false));
        assert!(!z.is_animating());
        assert_eq!(z.row_height(), ROW_H_DEFAULT + ZOOM_STEP);
    }

    #[test]
    fn wiggle_amplitude_and_phase_are_bounded() {
        assert_eq!(wiggle_amplitude_deg(16.0), 8.0);
        assert!(wiggle_amplitude_deg(40.0) < 8.0 && wiggle_amplitude_deg(40.0) > 1.2);
        assert_eq!(wiggle_radians(16.0, 0.0, "folder-a"), 0.0);
        // It rests after three swings, so the window stops redrawing for it.
        assert_eq!(wiggle_radians(16.0, WIGGLE_TOTAL, "folder-a"), 0.0);
        assert_eq!(wiggle_radians(16.0, 60.0, "folder-b"), 0.0);
        let max_rad = 8.0_f32.to_radians() + 1e-4;
        for step in 0..40 {
            let a = wiggle_radians(16.0, step as f64 * 0.015, "folder-a");
            assert!(a.abs() <= max_rad);
        }
    }

    #[test]
    fn keyboard_selection_glides_and_settles() {
        let mut ks = KeyboardSel::default();
        ks.start(2, 5, 1.0);
        assert!(ks.is_active());
        assert!(ks.tick(1.09));
        assert!(ks.presented_row() > 2.0 && ks.presented_row() < 5.0);
        assert!(ks.tick(1.20));
        assert!(!ks.is_active());
        assert_eq!(ks.presented_row(), 5.0);
    }

    #[test]
    fn row_reorder_decays_to_zero() {
        let mut rr = RowReorder::default();
        let mut map = HashMap::new();
        map.insert("a".to_string(), 3.0);
        rr.start(map, 10.0);
        assert!(rr.is_active());
        assert!(rr.tick(10.09));
        let mid = rr.offset_px("a", 22.0);
        assert!(mid > 0.0 && mid < 66.0);
        assert!(rr.tick(10.20));
        assert!(!rr.is_active());
        assert_eq!(rr.offset_px("a", 22.0), 0.0);
    }
}
