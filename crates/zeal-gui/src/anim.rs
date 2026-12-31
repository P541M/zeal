//! Smooth UI animation helpers and context-window gauge color logic.

use crate::models::ReasoningLevel;
use crate::theme::{ThemeMode, ThemeTokens, radius};
use std::f32::consts::TAU;
use std::time::{Duration, Instant};

/// Standard duration for sliding pane open/close transitions.
pub const PANE_SLIDE_DURATION: Duration = Duration::from_millis(200);
/// Standard duration for composer docking from centered launchpad into the compact bottom pill.
pub const COMPOSER_DOCK_DURATION: Duration = Duration::from_millis(240);
/// Standard duration for popup / modal entrance transitions.
pub const POPUP_ENTER_DURATION: Duration = Duration::from_millis(160);
/// Standard duration for Settings workspace exit fade transitions.
pub const SETTINGS_EXIT_DURATION: Duration = Duration::from_millis(120);
/// Standard duration for the blooming model selector popup entrance.
pub const MODEL_POPUP_DURATION: Duration = Duration::from_millis(180);
/// Standard duration for reasoning slider thumb snap transitions.
pub const REASONING_THUMB_DURATION: Duration = Duration::from_millis(160);
/// Period in seconds for the subtle thermal shimmer wave at High / Extra High.
pub const THERMAL_SHIMMER_PERIOD_SECS: f32 = 2.2;
/// Standard duration for dynamic context-window ring fill transitions.
pub const CONTEXT_RING_DURATION: Duration = Duration::from_millis(320);
/// Standard text-caret blink half-period (visible for 530ms, hidden for 530ms).
pub const CARET_BLINK_INTERVAL: Duration = Duration::from_millis(530);

/// Stateful cubic ease-out tween for continuous GPUI animations (pane slides,
/// dynamic progress rings, etc.) that support mid-flight retargeting.
#[derive(Debug, Clone, Copy)]
pub struct SmoothValue {
    from: f32,
    to: f32,
    started_at: Option<Instant>,
    duration: Duration,
}

impl SmoothValue {
    /// Creates a settled animation value at `initial`.
    #[must_use]
    pub const fn new(initial: f32, duration: Duration) -> Self {
        Self {
            from: initial,
            to: initial,
            started_at: None,
            duration,
        }
    }

    /// Updates the target value at `now`. When `reduced_motion` is true (or
    /// duration is zero), snaps immediately to `target`.
    pub fn set_target_at(&mut self, target: f32, now: Instant, reduced_motion: bool) {
        self.set_target_with_duration_at(target, self.duration, now, reduced_motion);
    }

    /// Updates the target value at `now` using an explicit transition `duration`.
    /// When `reduced_motion` is true (or `duration` is zero), snaps immediately to `target`.
    pub fn set_target_with_duration_at(
        &mut self,
        target: f32,
        duration: Duration,
        now: Instant,
        reduced_motion: bool,
    ) {
        if (self.to - target).abs() <= 0.0005 {
            if reduced_motion {
                self.from = target;
                self.started_at = None;
            }
            return;
        }
        if reduced_motion || duration.is_zero() {
            self.from = target;
            self.to = target;
            self.duration = duration;
            self.started_at = None;
            return;
        }
        self.from = self.value_at(now);
        self.to = target;
        self.duration = duration;
        self.started_at = Some(now);
    }

    /// Evaluates the eased value at `now`.
    #[must_use]
    pub fn value_at(&self, now: Instant) -> f32 {
        let Some(start) = self.started_at else {
            return self.to;
        };
        let total = self.duration.as_secs_f32();
        if total <= 0.0 {
            return self.to;
        }
        let t = (now.saturating_duration_since(start).as_secs_f32() / total).clamp(0.0, 1.0);
        let eased = ease_out_cubic(t);
        self.from + (self.to - self.from) * eased
    }

    /// Returns `true` while the tween is actively progressing at `now`.
    #[must_use]
    pub fn is_animating(&self, now: Instant) -> bool {
        let Some(start) = self.started_at else {
            return false;
        };
        now.saturating_duration_since(start) < self.duration
    }

    /// Clears the active timestamp once the tween has finished at `now`.
    pub fn settle_if_done(&mut self, now: Instant) {
        if let Some(start) = self.started_at
            && now.saturating_duration_since(start) >= self.duration
        {
            self.from = self.to;
            self.started_at = None;
        }
    }
}

/// Resting layout mode for a main or side chat composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerDockMode {
    /// Generous centered launchpad composer (~120 px tall).
    Launchpad,
    /// Compact docked pill composer anchored at the bottom (~48 px tall when empty/single-line).
    Docked,
}

impl ComposerDockMode {
    const fn target(self) -> f32 {
        match self {
            Self::Launchpad => 0.0,
            Self::Docked => 1.0,
        }
    }
}

/// Stateful eased transition between [`ComposerDockMode::Launchpad`] (`0.0`)
/// and [`ComposerDockMode::Docked`] (`1.0`).
#[derive(Debug, Clone, Copy)]
pub struct ComposerDockTransition {
    anim: SmoothValue,
    mode: ComposerDockMode,
}

impl ComposerDockTransition {
    /// Creates a settled transition at `mode`.
    #[must_use]
    pub const fn new(mode: ComposerDockMode) -> Self {
        Self {
            anim: SmoothValue::new(mode.target(), COMPOSER_DOCK_DURATION),
            mode,
        }
    }

    /// Returns the target resting mode.
    #[must_use]
    pub const fn mode(&self) -> ComposerDockMode {
        self.mode
    }

    /// Snaps immediately to `mode` without animating (used on history replay or fresh reset).
    pub fn snap(&mut self, mode: ComposerDockMode) {
        self.mode = mode;
        self.anim = SmoothValue::new(mode.target(), COMPOSER_DOCK_DURATION);
    }

    /// Transitions smoothly to `mode` starting at `now`, or snaps immediately when `reduced_motion` is set.
    pub fn transition_to(&mut self, mode: ComposerDockMode, now: Instant, reduced_motion: bool) {
        self.mode = mode;
        self.anim.set_target_at(mode.target(), now, reduced_motion);
    }

    /// Evaluates the normalized eased progress in `0.0..=1.0` at `now`.
    #[must_use]
    pub fn progress_at(&self, now: Instant) -> f32 {
        self.anim.value_at(now).clamp(0.0, 1.0)
    }

    /// Returns `true` while the dock transition is actively animating at `now`.
    #[must_use]
    pub fn is_animating(&self, now: Instant) -> bool {
        self.anim.is_animating(now)
    }

    /// Clears active animation timestamps once complete at `now`.
    pub fn settle_if_done(&mut self, now: Instant) {
        self.anim.settle_if_done(now);
    }
}

/// Synchronized composer outer/inner geometry for a single frame of the dock transition.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ComposerDockGeometry {
    /// Normalized dock progress in `0.0..=1.0` (`0.0` = centered launchpad, `1.0` = docked pill).
    pub progress: f32,
    /// Flex-grow weight for the top region above the composer (`1.0 + progress`).
    pub top_flex_grow: f32,
    /// Flex-grow weight for the bottom spacer below the composer (`1.0 - progress`).
    pub bottom_flex_grow: f32,
    /// Outer corner radius in logical px.
    pub corner_radius: f32,
    /// Horizontal inner padding in logical px.
    pub pad_x: f32,
    /// Vertical inner padding in logical px.
    pub pad_y: f32,
    /// Minimum height of the inner composer body (input + inline/bottom controls) in logical px.
    pub body_min_h: f32,
    /// Left inset on the input wrapper to clear the inline Attach button.
    pub input_pad_left: f32,
    /// Right inset on the input wrapper to clear the inline Send/Stop controls.
    pub input_pad_right: f32,
    /// Bottom inset on the input wrapper to clear the stacked action row in launchpad/multiline mode.
    pub input_pad_bottom: f32,
}

impl ComposerDockGeometry {
    /// Computes synchronized layout metrics for `progress ∈ 0.0..=1.0`.
    ///
    /// - When `stacked` is `false` (empty or single-line draft without attachments/quotes),
    ///   the composer eases from a ~120 px centered box (20 px radius) into a ~48 px
    ///   single-line pill (24 px radius) with inline attach/send controls.
    /// - When `stacked` is `true` (multiline draft, attachments, or quote), the composer
    ///   keeps full input width with the action row underneath while still docking vertically.
    #[must_use]
    pub fn compute(
        progress: f32,
        compact: bool,
        stacked: bool,
        left_controls_w: f32,
        right_controls_w: f32,
    ) -> Self {
        let p = progress.clamp(0.0, 1.0);
        let inline_t = if stacked { 0.0 } else { p };
        let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;

        let launch_pad_x = if compact { 12.0 } else { 16.0 };
        let docked_pad_x = if compact { 10.0 } else { 12.0 };
        let launch_pad_y = if compact { 10.0 } else { 14.0 };
        let docked_inline_pad_y = if compact { 6.0 } else { 9.0 };
        let docked_stacked_pad_y = if compact { 9.0 } else { 12.0 };
        let target_pad_y = if stacked {
            docked_stacked_pad_y
        } else {
            docked_inline_pad_y
        };

        let launch_body_min_h = if compact { 76.0 } else { 90.0 };
        let docked_stacked_body_min_h = if compact { 58.0 } else { 66.0 };
        let docked_inline_body_min_h = 28.0;
        let target_body_min_h = if stacked {
            docked_stacked_body_min_h
        } else {
            docked_inline_body_min_h
        };

        let docked_pill_radius = if compact { 21.0 } else { 24.0 };
        let stacked_bottom_clearance = if compact { 34.0 } else { 38.0 };

        Self {
            progress: p,
            top_flex_grow: 1.0 + p,
            bottom_flex_grow: 1.0 - p,
            corner_radius: lerp(radius::COMPOSER, docked_pill_radius, inline_t),
            pad_x: lerp(launch_pad_x, docked_pad_x, inline_t),
            pad_y: lerp(launch_pad_y, target_pad_y, p),
            body_min_h: lerp(launch_body_min_h, target_body_min_h, p),
            input_pad_left: lerp(0.0, left_controls_w.max(0.0), inline_t),
            input_pad_right: lerp(0.0, right_controls_w.max(0.0), inline_t),
            input_pad_bottom: lerp(stacked_bottom_clearance, 0.0, inline_t),
        }
    }
}

/// Smooth cubic ease-out curve in `0.0..=1.0`.
#[must_use]
pub fn ease_out_cubic(t: f32) -> f32 {
    let clamped = t.clamp(0.0, 1.0);
    1.0 - (1.0 - clamped).powi(3)
}

/// Parametric CSS `cubic-bezier(x1, y1, x2, y2)` easing curve.
///
/// Matches CSS `animation-timing-function` and Web Animations API
/// `cubic-bezier(...)` for control points with `x1, x2 ∈ [0.0, 1.0]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicBezier {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
}

impl CubicBezier {
    /// Standard CSS `ease-in-out`: `cubic-bezier(0.42, 0.0, 0.58, 1.0)`.
    pub const EASE_IN_OUT: Self = Self::new(0.42, 0.0, 0.58, 1.0);

    /// Creates a cubic Bézier curve from its two inner control points.
    #[must_use]
    pub const fn new(x1: f32, y1: f32, x2: f32, y2: f32) -> Self {
        Self { x1, y1, x2, y2 }
    }

    /// Evaluates the eased output for normalized progress `t ∈ 0.0..=1.0`.
    #[must_use]
    pub fn sample(self, t: f32) -> f32 {
        if !t.is_finite() || t <= 0.0 {
            return 0.0;
        }
        if t >= 1.0 {
            return 1.0;
        }

        let cx = 3.0 * self.x1;
        let bx = 3.0 * (self.x2 - self.x1) - cx;
        let ax = 1.0 - cx - bx;

        let cy = 3.0 * self.y1;
        let by = 3.0 * (self.y2 - self.y1) - cy;
        let ay = 1.0 - cy - by;

        let sample_x = |u: f32| ((ax * u + bx) * u + cx) * u;
        let sample_dx = |u: f32| (3.0 * ax * u + 2.0 * bx) * u + cx;
        let sample_y = |u: f32| ((ay * u + by) * u + cy) * u;

        let mut u = t;
        for _ in 0..8 {
            let err = sample_x(u) - t;
            if err.abs() < 1e-6 {
                return sample_y(u);
            }
            let dx = sample_dx(u);
            if dx.abs() < 1e-6 {
                break;
            }
            u = (u - err / dx).clamp(0.0, 1.0);
        }

        if (sample_x(u) - t).abs() >= 1e-6 {
            let mut lo = 0.0_f32;
            let mut hi = 1.0_f32;
            u = t;
            for _ in 0..24 {
                let x = sample_x(u);
                if (x - t).abs() < 1e-6 {
                    break;
                }
                if x < t {
                    lo = u;
                } else {
                    hi = u;
                }
                u = 0.5 * (lo + hi);
            }
        }

        sample_y(u)
    }
}

/// Standard CSS `ease-in-out` (`cubic-bezier(0.42, 0.0, 0.58, 1.0)`).
#[must_use]
pub fn ease_in_out(t: f32) -> f32 {
    CubicBezier::EASE_IN_OUT.sample(t)
}

/// Returns the popup entrance duration respecting `reduced_motion`.
#[must_use]
pub const fn popup_duration(reduced_motion: bool) -> Duration {
    if reduced_motion {
        Duration::from_millis(1)
    } else {
        POPUP_ENTER_DURATION
    }
}

/// Returns the packed RGBA color token for the dynamic context-window ring:
/// - Green (`success`) while more than 20% context remains (`fill < 0.80`)
/// - Yellow (`warning`) in the last 20% (`0.80 <= fill < 0.95`)
/// - Red (`danger`) in the last 5% (`fill >= 0.95`)
#[must_use]
pub fn context_ring_color(fill_fraction: f32, tokens: &ThemeTokens) -> u32 {
    let f = fill_fraction.clamp(0.0, 1.0);
    if f >= 0.95 {
        tokens.danger
    } else if f >= 0.80 {
        tokens.warning
    } else {
        tokens.success
    }
}

/// Linearly interpolates two packed `0xRRGGBBAA` colors by `t ∈ 0.0..=1.0`.
#[must_use]
pub fn lerp_packed_rgba(a: u32, b: u32, t: f32) -> u32 {
    let f = t.clamp(0.0, 1.0);
    let mix = |shift: u32| -> u32 {
        let ca = f32::from(((a >> shift) & 0xFF) as u8);
        let cb = f32::from(((b >> shift) & 0xFF) as u8);
        ((ca + (cb - ca) * f).round().clamp(0.0, 255.0)) as u32
    };
    (mix(24) << 24) | (mix(16) << 16) | (mix(8) << 8) | mix(0)
}

/// Returns the packed `0xRRGGBBAA` color with its alpha channel replaced by `alpha ∈ 0.0..=1.0`.
#[must_use]
pub fn with_packed_alpha(packed: u32, alpha: f32) -> u32 {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
    (packed & 0xFFFF_FF00) | (a & 0xFF)
}

/// Returns the packed `0xRRGGBBAA` thermal color for `level` in `mode`.
/// Progresses from cool/neutral (`Off` / `Low`) through Zeal's warm accent (`Medium`)
/// to glowing amber-orange (`High`) and luminous coral-crimson (`XHigh`).
#[must_use]
pub const fn thermal_reasoning_color(
    level: ReasoningLevel,
    mode: ThemeMode,
    tokens: &ThemeTokens,
) -> u32 {
    match (level, mode) {
        (ReasoningLevel::Off, _) => tokens.text_muted,
        (ReasoningLevel::Low, ThemeMode::Dark) => 0x46C994FF,
        (ReasoningLevel::Low, ThemeMode::Light) => 0x1B8A63FF,
        (ReasoningLevel::Medium, _) => tokens.accent,
        (ReasoningLevel::High, ThemeMode::Dark) => 0xFF8B3DFF,
        (ReasoningLevel::High, ThemeMode::Light) => 0xD45E14FF,
        (ReasoningLevel::XHigh | ReasoningLevel::Max | ReasoningLevel::Ultra, ThemeMode::Dark) => {
            0xFF5468FF
        }
        (ReasoningLevel::XHigh | ReasoningLevel::Max | ReasoningLevel::Ultra, ThemeMode::Light) => {
            0xD12E47FF
        }
    }
}

/// [`thermal_reasoning_color`] for text, which needs more contrast than a fill.
#[must_use]
pub const fn thermal_text_color(
    level: ReasoningLevel,
    mode: ThemeMode,
    tokens: &ThemeTokens,
) -> u32 {
    match level {
        ReasoningLevel::Medium => tokens.accent_text,
        _ => thermal_reasoning_color(level, mode, tokens),
    }
}

/// Smoothly interpolates the thermal color along `stops` at normalized `fraction ∈ 0.0..=1.0`.
#[must_use]
pub fn thermal_color_at_fraction(
    stops: &[ReasoningLevel],
    fraction: f32,
    mode: ThemeMode,
    tokens: &ThemeTokens,
) -> u32 {
    if stops.is_empty() {
        return tokens.text_muted;
    }
    if stops.len() == 1 {
        return thermal_reasoning_color(stops[0], mode, tokens);
    }
    let f = fraction.clamp(0.0, 1.0);
    let scaled = f * ((stops.len() - 1) as f32);
    let lo = (scaled.floor() as usize).min(stops.len() - 1);
    let hi = (lo + 1).min(stops.len() - 1);
    let local_t = scaled - (lo as f32);
    let ca = thermal_reasoning_color(stops[lo], mode, tokens);
    let cb = thermal_reasoning_color(stops[hi], mode, tokens);
    lerp_packed_rgba(ca, cb, local_t)
}

/// Computes the opacity (`0.0..=1.0`, `0.0` = unlit) for a single cell `(col, row)`
/// inside Zeal's compact 3-row OLED compute-core dot-matrix reasoning slider.
///
/// - `col`: zero-based column index across the groove.
/// - `row`: zero-based row index (`0..3`).
/// - `col_u`: normalized position of this column along the full track (`0.0..=1.0`).
/// - `intensity`: active reasoning thermal intensity (`0.0..=1.0`).
/// - `phase`: continuous cyclic phase in `0.0..1.0` (`0.0` under reduced motion).
#[must_use]
pub fn thermal_matrix_cell(col: usize, row: usize, col_u: f32, intensity: f32, phase: f32) -> f32 {
    let w = intensity.clamp(0.0, 1.0);
    let u = col_u.clamp(0.0, 1.0);
    if w <= 0.05 {
        // Dormant state: only subtle middle-row baseline dots every 3rd column.
        return if row == 1 && col % 3 == 0 { 0.22 } else { 0.0 };
    }

    // Deterministic spatial hash in 0.0..=1.0 for organic compute-core sparkle.
    let seed = (col as u32)
        .wrapping_mul(374_761_393)
        .wrapping_add((row as u32).wrapping_mul(668_265_263));
    let mixed = (seed ^ (seed >> 13)).wrapping_mul(1_274_126_177);
    let cell_hash = ((mixed ^ (mixed >> 16)) & 0xFFFF) as f32 / 65535.0;

    // Smooth traveling wave + subtle per-cell twinkle (integer-cyclic over phase ∈ [0, 1)).
    let cycles = if w >= 0.90 {
        3.0
    } else if w >= 0.65 {
        2.0
    } else {
        1.0
    };
    let c = col as f32;
    let r = row as f32;
    let drift = 0.5 + 0.5 * (c * 0.48 - r * 1.15 - phase * TAU * cycles).sin();
    let shimmer = 0.5 + 0.5 * (c * 0.91 + r * 2.3 + phase * TAU * cycles).cos();

    // Density ramps smoothly from left to right AND with reasoning intensity.
    let ramp = 0.18 + 0.82 * u.powf(0.85);
    let density = (w * 0.55 + ramp * (0.28 + 0.52 * w)).clamp(0.0, 1.0);
    let activation = density * (0.68 + 0.32 * drift) - cell_hash * (0.72 - 0.36 * w);

    if activation <= 0.06 {
        return 0.0;
    }
    ((activation * 1.35) * (0.65 + 0.35 * shimmer)).clamp(0.14, 1.0)
}

/// Maps a pointer X coordinate onto normalized `0.0..=1.0` along an inset slider track.
/// Safely returns `0.0` when bounds are degenerate (`usable_width <= 0.0`).
#[must_use]
pub fn slider_fraction_from_x(
    pointer_x: f32,
    track_left: f32,
    track_width: f32,
    inset_px: f32,
) -> f32 {
    let usable = track_width - 2.0 * inset_px;
    if !usable.is_finite() || usable <= 0.5 || !pointer_x.is_finite() {
        return 0.0;
    }
    ((pointer_x - (track_left + inset_px)) / usable).clamp(0.0, 1.0)
}

/// Returns the nearest discrete stop index in `0..stop_count` for `fraction ∈ 0.0..=1.0`.
#[must_use]
pub fn nearest_stop_index(fraction: f32, stop_count: usize) -> usize {
    if stop_count <= 1 {
        return 0;
    }
    let f = fraction.clamp(0.0, 1.0);
    (f * ((stop_count - 1) as f32))
        .round()
        .clamp(0.0, (stop_count - 1) as f32) as usize
}

/// Returns the normalized `0.0..=1.0` track position of `index` among `stop_count` stops.
#[must_use]
pub fn stop_fraction(index: usize, stop_count: usize) -> f32 {
    if stop_count <= 1 {
        return 0.0;
    }
    (index.min(stop_count - 1) as f32) / ((stop_count - 1) as f32)
}

/// Returns whether the blinking text caret should be visible at `now` given
/// `last_activity` (always stays solid immediately after a keystroke and when
/// `reduced_motion` is enabled).
#[must_use]
pub fn caret_is_visible(last_activity: Instant, now: Instant, reduced_motion: bool) -> bool {
    if reduced_motion {
        return true;
    }
    let period_ms = CARET_BLINK_INTERVAL.as_millis().max(1);
    let elapsed_ms = now.saturating_duration_since(last_activity).as_millis();
    (elapsed_ms / period_ms) % 2 == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{SurfaceStyle, ThemeMode};

    #[test]
    fn smooth_value_eases_between_targets_and_settles() {
        let t0 = Instant::now();
        let mut anim = SmoothValue::new(0.0, Duration::from_millis(200));
        assert!(!anim.is_animating(t0));
        assert_eq!(anim.value_at(t0), 0.0);

        anim.set_target_at(1.0, t0, false);
        assert!(anim.is_animating(t0));
        let mid = anim.value_at(t0 + Duration::from_millis(100));
        assert!(mid > 0.5 && mid < 1.0, "expected ease-out > 0.5, got {mid}");

        let end = t0 + Duration::from_millis(200);
        assert!(!anim.is_animating(end));
        assert_eq!(anim.value_at(end), 1.0);
        anim.settle_if_done(end);
        assert_eq!(anim.value_at(end), 1.0);
    }

    #[test]
    fn smooth_value_snaps_immediately_under_reduced_motion() {
        let t0 = Instant::now();
        let mut anim = SmoothValue::new(0.0, Duration::from_millis(200));
        anim.set_target_at(1.0, t0, true);
        assert!(!anim.is_animating(t0));
        assert_eq!(anim.value_at(t0), 1.0);
    }

    #[test]
    fn smooth_value_supports_asymmetric_reversal_and_reduced_motion_snap() {
        let t0 = Instant::now();
        assert_eq!(POPUP_ENTER_DURATION, Duration::from_millis(160));
        assert_eq!(SETTINGS_EXIT_DURATION, Duration::from_millis(120));

        let mut anim = SmoothValue::new(0.0, POPUP_ENTER_DURATION);
        assert!(!anim.is_animating(t0));

        anim.set_target_with_duration_at(1.0, POPUP_ENTER_DURATION, t0, false);
        assert!(anim.is_animating(t0));
        let opened = t0 + POPUP_ENTER_DURATION;
        assert!(!anim.is_animating(opened));
        assert_eq!(anim.value_at(opened), 1.0);

        anim.set_target_with_duration_at(0.0, SETTINGS_EXIT_DURATION, opened, false);
        assert!(anim.is_animating(opened));
        let mid_exit = opened + Duration::from_millis(60);
        let mid_val = anim.value_at(mid_exit);
        assert!(
            mid_val > 0.0 && mid_val < 0.5,
            "expected eased exit below 0.5 at 60/120ms, got {mid_val}"
        );

        // Immediate reopen reverses smoothly from the current opacity without resetting to 0.
        anim.set_target_with_duration_at(1.0, POPUP_ENTER_DURATION, mid_exit, false);
        assert!(anim.is_animating(mid_exit));
        assert!((anim.value_at(mid_exit) - mid_val).abs() < 0.001);
        let reopen_mid = mid_exit + Duration::from_millis(80);
        assert!(anim.value_at(reopen_mid) > mid_val);
        let reopen_end = mid_exit + POPUP_ENTER_DURATION;
        assert!(!anim.is_animating(reopen_end));
        assert_eq!(anim.value_at(reopen_end), 1.0);

        // Reduced motion snaps immediately even mid-flight when target matches or changes.
        anim.set_target_with_duration_at(0.0, SETTINGS_EXIT_DURATION, reopen_end, false);
        assert!(anim.is_animating(reopen_end));
        anim.set_target_with_duration_at(
            0.0,
            SETTINGS_EXIT_DURATION,
            reopen_end + Duration::from_millis(20),
            true,
        );
        assert!(!anim.is_animating(reopen_end + Duration::from_millis(20)));
        assert_eq!(anim.value_at(reopen_end + Duration::from_millis(20)), 0.0);
    }

    #[test]
    fn context_ring_color_matches_green_yellow_red_thresholds() {
        let tokens = ThemeTokens::for_mode(ThemeMode::Dark, SurfaceStyle::Solid);
        assert_eq!(context_ring_color(0.0, &tokens), tokens.success);
        assert_eq!(context_ring_color(0.79, &tokens), tokens.success);
        assert_eq!(context_ring_color(0.80, &tokens), tokens.warning);
        assert_eq!(context_ring_color(0.94, &tokens), tokens.warning);
        assert_eq!(context_ring_color(0.95, &tokens), tokens.danger);
        assert_eq!(context_ring_color(1.0, &tokens), tokens.danger);
    }

    #[test]
    fn caret_blinks_on_interval_and_stays_solid_under_reduced_motion() {
        let t0 = Instant::now();
        assert!(caret_is_visible(t0, t0, false));
        assert!(caret_is_visible(t0, t0 + Duration::from_millis(200), false));
        assert!(!caret_is_visible(t0, t0 + CARET_BLINK_INTERVAL, false));
        assert!(caret_is_visible(t0, t0 + CARET_BLINK_INTERVAL * 2, false));
        assert!(caret_is_visible(t0, t0 + CARET_BLINK_INTERVAL, true));
    }

    #[test]
    fn thermal_colors_progress_across_levels_in_dark_and_light() {
        use crate::models::ReasoningLevel as R;

        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let tokens = ThemeTokens::for_mode(mode, SurfaceStyle::Solid);
            let colors: Vec<u32> = [R::Off, R::Low, R::Medium, R::High, R::XHigh]
                .into_iter()
                .map(|lvl| thermal_reasoning_color(lvl, mode, &tokens))
                .collect();
            for pair in colors.windows(2) {
                assert_ne!(pair[0], pair[1], "adjacent thermal levels must differ");
            }
            let stops = [R::Low, R::Medium, R::High, R::XHigh];
            let at_start = thermal_color_at_fraction(&stops, 0.0, mode, &tokens);
            let at_end = thermal_color_at_fraction(&stops, 1.0, mode, &tokens);
            let at_mid = thermal_color_at_fraction(&stops, 0.5, mode, &tokens);
            assert_eq!(at_start, colors[1]);
            assert_eq!(at_end, colors[4]);
            assert_ne!(at_mid, at_start);
            assert_ne!(at_mid, at_end);
        }
    }

    #[test]
    fn thermal_matrix_cell_densifies_with_intensity_and_stays_in_bounds() {
        assert_eq!(thermal_matrix_cell(0, 1, 0.5, 0.0, 0.25), 0.22);
        assert_eq!(thermal_matrix_cell(1, 0, 0.5, 0.0, 0.25), 0.0);

        let energy = |intensity: f32| -> f32 {
            let mut sum = 0.0;
            for col in 0..32 {
                let u = col as f32 / 31.0;
                for row in 0..3 {
                    let a = thermal_matrix_cell(col, row, u, intensity, 0.3);
                    assert!((0.0..=1.0).contains(&a), "cell alpha out of bounds: {a}");
                    sum += a;
                }
            }
            sum / 96.0
        };

        let e_low = energy(0.25);
        let e_med = energy(0.50);
        let e_high = energy(0.78);
        let e_xhigh = energy(1.0);
        assert!(e_low < e_med && e_med < e_high && e_high < e_xhigh);
    }

    #[test]
    fn slider_fraction_and_snap_handle_edges_and_degenerate_bounds() {
        assert_eq!(slider_fraction_from_x(50.0, 0.0, 0.0, 10.0), 0.0);
        assert_eq!(slider_fraction_from_x(50.0, 0.0, 15.0, 10.0), 0.0);
        assert_eq!(slider_fraction_from_x(-20.0, 100.0, 220.0, 10.0), 0.0);
        assert_eq!(slider_fraction_from_x(500.0, 100.0, 220.0, 10.0), 1.0);
        let mid = slider_fraction_from_x(210.0, 100.0, 220.0, 10.0);
        assert!((mid - 0.5).abs() < 0.001, "expected 0.5, got {mid}");

        assert_eq!(nearest_stop_index(0.0, 4), 0);
        assert_eq!(nearest_stop_index(1.0, 4), 3);
        assert_eq!(nearest_stop_index(0.5, 5), 2);
        assert_eq!(nearest_stop_index(0.6, 2), 1);
        assert_eq!(stop_fraction(0, 1), 0.0);
        assert!((stop_fraction(1, 4) - (1.0 / 3.0)).abs() < 0.001);
    }

    #[test]
    fn cubic_bezier_matches_endpoints_symmetry_and_fast_out_curves() {
        assert_eq!(ease_in_out(-0.5), 0.0);
        assert_eq!(ease_in_out(0.0), 0.0);
        assert_eq!(ease_in_out(1.0), 1.0);
        assert_eq!(ease_in_out(1.5), 1.0);
        assert_eq!(ease_in_out(f32::NAN), 0.0);

        // CSS ease-in-out (0.42, 0, 0.58, 1) is point-symmetric about (0.5, 0.5).
        assert!((ease_in_out(0.5) - 0.5).abs() < 1e-5);
        for step in 1..10 {
            let t = step as f32 / 10.0;
            let mirror = ease_in_out(t) + ease_in_out(1.0 - t);
            assert!(
                (mirror - 1.0).abs() < 1e-4,
                "ease_in_out({t}) + ease_in_out({}) = {mirror}",
                1.0 - t
            );
        }
        assert!(ease_in_out(0.25) < 0.25, "ease-in-out should start slow");
        assert!(ease_in_out(0.75) > 0.75, "ease-in-out should finish slow");

        // Fast-out launch curve (0.2, 0.75, 0.22, 1.0) rises rapidly and monotonically.
        let fast_out = CubicBezier::new(0.2, 0.75, 0.22, 1.0);
        let mut prev = 0.0_f32;
        for step in 1..=20 {
            let t = step as f32 / 20.0;
            let y = fast_out.sample(t);
            assert!(y >= prev, "curve must be monotonic at t={t}: {y} < {prev}");
            prev = y;
        }
        assert!(
            fast_out.sample(0.25) > 0.60,
            "fast-out curve should exceed 0.60 by t=0.25"
        );
    }

    #[test]
    fn composer_dock_transition_eases_snaps_and_honors_reduced_motion() {
        let t0 = Instant::now();
        let mut dock = ComposerDockTransition::new(ComposerDockMode::Launchpad);
        assert_eq!(dock.mode(), ComposerDockMode::Launchpad);
        assert_eq!(dock.progress_at(t0), 0.0);
        assert!(!dock.is_animating(t0));

        // First accepted message eases smoothly from 0.0 -> 1.0.
        dock.transition_to(ComposerDockMode::Docked, t0, false);
        assert_eq!(dock.mode(), ComposerDockMode::Docked);
        assert!(dock.is_animating(t0));
        let mid = dock.progress_at(t0 + COMPOSER_DOCK_DURATION / 2);
        assert!(mid > 0.5 && mid < 1.0, "expected ease-out > 0.5, got {mid}");

        let end = t0 + COMPOSER_DOCK_DURATION;
        assert!(!dock.is_animating(end));
        assert_eq!(dock.progress_at(end), 1.0);
        dock.settle_if_done(end);
        assert_eq!(dock.progress_at(end), 1.0);

        // Snap immediately resets without animating (restored history / fresh chat).
        dock.snap(ComposerDockMode::Launchpad);
        assert_eq!(dock.mode(), ComposerDockMode::Launchpad);
        assert_eq!(dock.progress_at(end), 0.0);
        assert!(!dock.is_animating(end));

        // Reduced motion reaches the final docked layout immediately.
        dock.transition_to(ComposerDockMode::Docked, end, true);
        assert_eq!(dock.mode(), ComposerDockMode::Docked);
        assert_eq!(dock.progress_at(end), 1.0);
        assert!(!dock.is_animating(end));
    }

    #[test]
    fn composer_dock_geometry_interpolates_height_radius_padding_and_preserves_multiline() {
        // Comfortable launchpad: ~120px outer box (2px border + 2*14 pad_y + 90 body_min_h).
        let launch = ComposerDockGeometry::compute(0.0, false, false, 36.0, 36.0);
        assert_eq!(launch.top_flex_grow, 1.0);
        assert_eq!(launch.bottom_flex_grow, 1.0);
        assert!((2.0 + 2.0 * launch.pad_y + launch.body_min_h - 120.0).abs() < 0.01);
        assert_eq!(launch.input_pad_left, 0.0);
        assert_eq!(launch.input_pad_right, 0.0);
        assert!(launch.input_pad_bottom > 30.0);

        // Mid-transition synchronizes flex weights, height, radius, and inline insets.
        let mid = ComposerDockGeometry::compute(0.5, false, false, 36.0, 36.0);
        assert!((mid.top_flex_grow - 1.5).abs() < 0.001);
        assert!((mid.bottom_flex_grow - 0.5).abs() < 0.001);
        assert!(mid.body_min_h < launch.body_min_h && mid.body_min_h > 28.0);
        assert!(mid.corner_radius > launch.corner_radius);
        assert!(mid.input_pad_left > 0.0 && mid.input_pad_left < 36.0);
        assert!(mid.input_pad_bottom > 0.0 && mid.input_pad_bottom < launch.input_pad_bottom);

        // Docked empty/single-line pill: ~48px outer box (2px border + 2*9 pad_y + 28 body_min_h).
        let docked = ComposerDockGeometry::compute(1.0, false, false, 36.0, 36.0);
        assert_eq!(docked.top_flex_grow, 2.0);
        assert_eq!(docked.bottom_flex_grow, 0.0);
        assert!((2.0 + 2.0 * docked.pad_y + docked.body_min_h - 48.0).abs() < 0.01);
        assert_eq!(docked.input_pad_left, 36.0);
        assert_eq!(docked.input_pad_right, 36.0);
        assert_eq!(docked.input_pad_bottom, 0.0);

        // Multiline draft while docked preserves full width & bottom action row clearance,
        // while staying docked at the bottom.
        let multi = ComposerDockGeometry::compute(1.0, false, true, 36.0, 36.0);
        assert_eq!(multi.bottom_flex_grow, 0.0);
        assert_eq!(multi.input_pad_left, 0.0);
        assert_eq!(multi.input_pad_right, 0.0);
        assert!(multi.input_pad_bottom > 30.0);
        assert_eq!(multi.corner_radius, launch.corner_radius);
    }
}
