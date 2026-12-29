//! Reusable native GPUI animated Zeal brand mark.
//!
//! Implements the approved motion system from `assets/brand/motion/README.md`
//! using the three crossing-arc subpaths from `assets/brand/zeal-mark-light.svg`
//! reordered into **left, center, right** order:
//!
//! - [`ZealMarkMode::Static`] — resting mark (also used under reduced motion).
//! - [`ZealMarkMode::Relay`] — active thinking loop (21 px default, 1500 ms period,
//!   0 / 240 / 480 ms initial delays, opacity 0.44 → 1.0 @ 30% → 0.44 @ 68%..100%).
//! - [`ZealMarkMode::Breathe`] — loading / reconnecting loop (74 px default, 2500 ms
//!   period, whole-mark scale 0.92 → 1.0 and opacity 0.58 → 1.0 @ 48%).
//! - [`ZealMarkMode::Launch`] — first-run monochrome v2 entrance (blank 0..230 ms,
//!   zoom + 3-path assembly, center-to-final dock over 1090..1650 ms into a 62 px box).
//!
//! All variants render in the monochrome theme foreground (`tokens.text_primary`
//! by default), keep a fixed layout box, fall back to the static mark under
//! `reduced_motion`, and stop requesting frames when hidden, offscreen, or settled.

use crate::anim::{
    CubicBezier, POPUP_ENTER_DURATION, ease_in_out, ease_out_cubic, with_packed_alpha,
};
use crate::theme::ThemeTokens;
use gpui::{
    Bounds, FillOptions, IntoElement, ParentElement, Path, PathBuilder, PathStyle, Pixels, Styled,
    canvas, div, point, px,
};
use std::time::{Duration, Instant};

/// Square SVG viewBox side length of `assets/brand/zeal-mark-light.svg`.
pub const VIEWBOX_SIZE: f32 = 256.0;
/// Center coordinate `(128, 128)` of the 256 × 256 SVG viewBox.
pub const VIEWBOX_CENTER: f32 = 128.0;

/// Default inline box size (logical px) for the Relay thinking mark.
pub const RELAY_SIZE_PX: f32 = 21.0;
/// Default standalone box size (logical px) for the Breathe loading mark.
pub const BREATHE_SIZE_PX: f32 = 74.0;
/// Default resting box size (logical px) for the Launch v2 welcome mark.
pub const LAUNCH_FINAL_SIZE_PX: f32 = 62.0;
/// Maximum large-stage box size (logical px) during Launch v2.
pub const LAUNCH_MAX_LARGE_BOX_PX: f32 = 260.0;

/// Cycle duration of the Relay loop.
pub const RELAY_PERIOD: Duration = Duration::from_millis(1500);
/// One-time initial start delays for the left, center, and right Relay paths.
pub const RELAY_DELAYS: [Duration; 3] = [
    Duration::from_millis(0),
    Duration::from_millis(240),
    Duration::from_millis(480),
];
/// Minimum (resting-valley) path opacity in the Relay loop.
pub const RELAY_MIN_OPACITY: f32 = 0.44;
/// Normalized keyframe offset where each Relay path reaches full opacity.
pub const RELAY_PEAK_OFFSET: f32 = 0.30;
/// Normalized keyframe offset where each Relay path returns to [`RELAY_MIN_OPACITY`].
pub const RELAY_RETURN_OFFSET: f32 = 0.68;

/// Cycle duration of the Breathe loop.
pub const BREATHE_PERIOD: Duration = Duration::from_millis(2500);
/// Normalized keyframe offset where Breathe peaks at full scale and opacity.
pub const BREATHE_PEAK_OFFSET: f32 = 0.48;
/// Minimum whole-mark scale in the Breathe loop.
pub const BREATHE_MIN_SCALE: f32 = 0.92;
/// Minimum whole-mark opacity in the Breathe loop.
pub const BREATHE_MIN_OPACITY: f32 = 0.58;

/// Absolute start time of the Launch v2 whole-mark zoom/fade-in.
pub const LAUNCH_ZOOM_START: Duration = Duration::from_millis(230);
/// Duration of the Launch v2 whole-mark zoom/fade-in (ends at 770 ms).
pub const LAUNCH_ZOOM_DURATION: Duration = Duration::from_millis(540);
/// Absolute start times of the left, center, and right Launch v2 path assemblies.
pub const LAUNCH_PATH_STARTS: [Duration; 3] = [
    Duration::from_millis(230),
    Duration::from_millis(340),
    Duration::from_millis(450),
];
/// Duration of each Launch v2 path assembly (last path finishes at 1070 ms).
pub const LAUNCH_PATH_DURATION: Duration = Duration::from_millis(620);
/// Absolute start time of the Launch v2 center-to-final dock transition.
pub const LAUNCH_DOCK_START: Duration = Duration::from_millis(1090);
/// Duration of the Launch v2 center-to-final dock transition (ends at 1650 ms).
pub const LAUNCH_DOCK_DURATION: Duration = Duration::from_millis(560);
/// Elapsed time at which the Launch v2 mark itself reaches its final settled pose.
pub const LAUNCH_MARK_SETTLE: Duration = Duration::from_millis(1650);

/// Absolute start time of the first Launch v2 welcome content reveal.
pub const LAUNCH_CONTENT_START: Duration = Duration::from_millis(1650);
/// Stagger interval between consecutive Launch v2 welcome content items.
pub const LAUNCH_CONTENT_STAGGER: Duration = Duration::from_millis(95);
/// Duration of each Launch v2 welcome content item fade/rise.
pub const LAUNCH_CONTENT_DURATION: Duration = Duration::from_millis(485);
/// Vertical rise distance (logical px) for each Launch v2 content item.
pub const LAUNCH_CONTENT_RISE_PX: f32 = 10.0;
/// Number of staggered content items in the approved Launch v2 welcome layout.
pub const LAUNCH_CONTENT_ITEM_COUNT: usize = 5;
/// Elapsed time at which the entire Launch v2 entrance (including 5 content items) finishes.
pub const LAUNCH_TOTAL_DURATION: Duration = Duration::from_millis(2515);

/// Duration used by [`ZealMarkState::transition_to_rest`] when easing an active
/// loop back to the resting mark.
pub const SETTLE_TO_REST_DURATION: Duration = POPUP_ENTER_DURATION;

/// Default Launch v2 curve: `cubic-bezier(0.2, 0.75, 0.22, 1.0)`.
pub const LAUNCH_DEFAULT_CURVE: CubicBezier = CubicBezier::new(0.2, 0.75, 0.22, 1.0);
/// Launch v2 zoom/fade-in curve: `cubic-bezier(0.2, 0.78, 0.26, 1.0)`.
pub const LAUNCH_ZOOM_CURVE: CubicBezier = CubicBezier::new(0.2, 0.78, 0.26, 1.0);
/// Launch v2 dock shrink/translate curve: `cubic-bezier(0.68, 0.0, 0.17, 1.0)`.
pub const LAUNCH_DOCK_CURVE: CubicBezier = CubicBezier::new(0.68, 0.0, 0.17, 1.0);

/// Initial SVG-unit `(tx, ty)` offsets for Launch v2 assembly (left, center, right).
const LAUNCH_PATH_INITIAL_OFFSETS_SVG: [[f32; 2]; 3] = [[-48.0, 12.0], [0.0, -32.0], [48.0, 12.0]];
/// Initial clockwise rotations (degrees) around `(128, 128)` for Launch v2 assembly.
const LAUNCH_PATH_INITIAL_ROTATIONS_DEG: [f32; 3] = [-12.0, 12.0, 12.0];
/// Maximum SVG-unit displacement during Launch v2 assembly (used for conservative culling).
const LAUNCH_MAX_ASSEMBLY_MARGIN_SVG: f32 = 56.0;

/// Default monochrome foreground color when the caller has not supplied one.
const DEFAULT_FOREGROUND_RGBA: u32 = 0xECEC_EFFF;

/// The three subpaths of the Zeal mark ordered **left, center, right**.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ZealMarkSegment {
    Left = 0,
    Center = 1,
    Right = 2,
}

impl ZealMarkSegment {
    /// All three segments in canonical left-to-right motion order.
    pub const ALL: [Self; 3] = [Self::Left, Self::Center, Self::Right];

    /// Zero-based index (`0` = left, `1` = center, `2` = right).
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Approved motion variants for the shared Zeal mark.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ZealMarkMode {
    /// Static mark at full opacity and resting geometry (also the reduced-motion fallback).
    #[default]
    Static,
    /// Thinking indicator loop: left → center → right opacity relay.
    Relay,
    /// Loading / reconnecting loop: whole-mark scale and opacity breath.
    Breathe,
    /// First-run v2 entrance: blank lead-in, path assembly + zoom, dock to welcome box.
    Launch,
}

impl ZealMarkMode {
    /// Default square box size (logical px) from `assets/brand/motion/README.md`.
    #[must_use]
    pub const fn default_size_px(self) -> f32 {
        match self {
            Self::Static | Self::Relay => RELAY_SIZE_PX,
            Self::Breathe => BREATHE_SIZE_PX,
            Self::Launch => LAUNCH_FINAL_SIZE_PX,
        }
    }
}

/// Transform and opacity of a single mark subpath at a sampled instant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SegmentPose {
    /// Translation `(tx, ty)` in 256 × 256 SVG viewBox units around `(128, 128)`.
    pub translate_svg: [f32; 2],
    /// Clockwise rotation in degrees around SVG center `(128, 128)`.
    pub rotate_deg: f32,
    /// Segment opacity in `0.0..=1.0` (multiplied by [`MarkFrame::opacity`]).
    pub opacity: f32,
}

impl SegmentPose {
    /// Resting subpath pose with identity transform and full opacity.
    pub const REST: Self = Self {
        translate_svg: [0.0, 0.0],
        rotate_deg: 0.0,
        opacity: 1.0,
    };

    #[must_use]
    fn lerp(from: Self, to: Self, t: f32) -> Self {
        let f = t.clamp(0.0, 1.0);
        Self {
            translate_svg: [
                lerp_f32(from.translate_svg[0], to.translate_svg[0], f),
                lerp_f32(from.translate_svg[1], to.translate_svg[1], f),
            ],
            rotate_deg: lerp_f32(from.rotate_deg, to.rotate_deg, f),
            opacity: lerp_f32(from.opacity, to.opacity, f).clamp(0.0, 1.0),
        }
    }
}

/// Evaluated pose of the entire Zeal mark at one point in time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MarkFrame {
    /// Whole-mark scale relative to the resting box size (includes Launch dock scale).
    pub scale: f32,
    /// Whole-mark center offset `(dx, dy)` in logical pixels from the resting box center.
    pub offset_px: [f32; 2],
    /// Whole-mark opacity in `0.0..=1.0`.
    pub opacity: f32,
    /// Per-segment poses ordered `[Left, Center, Right]`.
    pub segments: [SegmentPose; 3],
    /// `true` while the animation is still progressing and should request another frame.
    pub animating: bool,
}

impl MarkFrame {
    /// Resting, settled pose (`animating = false`).
    #[must_use]
    pub const fn rest() -> Self {
        Self {
            scale: 1.0,
            offset_px: [0.0, 0.0],
            opacity: 1.0,
            segments: [SegmentPose::REST; 3],
            animating: false,
        }
    }

    /// Combined opacity for `segment` (`self.opacity * segment.opacity`), clamped to `0.0..=1.0`.
    #[must_use]
    pub fn effective_opacity(&self, segment: ZealMarkSegment) -> f32 {
        (self.opacity * self.segments[segment.index()].opacity).clamp(0.0, 1.0)
    }

    /// Linearly interpolates two frames by `t ∈ 0.0..=1.0`.
    #[must_use]
    pub fn lerp(from: &Self, to: &Self, t: f32, animating: bool) -> Self {
        let f = t.clamp(0.0, 1.0);
        Self {
            scale: lerp_f32(from.scale, to.scale, f),
            offset_px: [
                lerp_f32(from.offset_px[0], to.offset_px[0], f),
                lerp_f32(from.offset_px[1], to.offset_px[1], f),
            ],
            opacity: lerp_f32(from.opacity, to.opacity, f).clamp(0.0, 1.0),
            segments: [
                SegmentPose::lerp(from.segments[0], to.segments[0], f),
                SegmentPose::lerp(from.segments[1], to.segments[1], f),
                SegmentPose::lerp(from.segments[2], to.segments[2], f),
            ],
            animating,
        }
    }
}

/// Geometry context needed to compute the Launch v2 center-to-final dock move.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LaunchLayout {
    /// Window viewport `(width, height)` in logical pixels.
    pub viewport_px: [f32; 2],
    /// Final resting center `(cx, cy)` of the mark box in window logical pixels.
    pub final_center_px: [f32; 2],
    /// Final resting square box side length in logical pixels (typically `62.0`).
    pub final_size_px: f32,
}

impl LaunchLayout {
    /// Large centered box side length: `min(0.47 * vw, 0.32 * vh, 260.0)`.
    #[must_use]
    pub fn large_box_px(&self) -> f32 {
        let vw = self.viewport_px[0].max(0.0);
        let vh = self.viewport_px[1].max(0.0);
        (vw * 0.47).min(vh * 0.32).min(LAUNCH_MAX_LARGE_BOX_PX)
    }

    /// Initial scale ratio `large_box_px / final_size_px` before docking begins.
    #[must_use]
    pub fn initial_dock_scale(&self) -> f32 {
        if !self.final_size_px.is_finite() || self.final_size_px <= 0.0 {
            return 1.0;
        }
        let scale = self.large_box_px() / self.final_size_px;
        if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        }
    }

    /// Initial translation `(dx, dy)` in logical pixels from the resting box center
    /// to the window center `(vw / 2, vh / 2)`.
    #[must_use]
    pub fn initial_center_offset_px(&self) -> [f32; 2] {
        [
            self.viewport_px[0] * 0.5 - self.final_center_px[0],
            self.viewport_px[1] * 0.5 - self.final_center_px[1],
        ]
    }
}

/// Opacity and vertical rise for a staggered Launch v2 welcome content item.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LaunchContentPose {
    /// Item opacity in `0.0..=1.0`.
    pub opacity: f32,
    /// Vertical offset in logical pixels (`10.0` before start, `0.0` when settled).
    pub translate_y_px: f32,
    /// `true` while this item has not finished revealing.
    pub animating: bool,
}

impl LaunchContentPose {
    /// Settled content pose (`opacity = 1.0, translate_y_px = 0.0, animating = false`).
    pub const REST: Self = Self {
        opacity: 1.0,
        translate_y_px: 0.0,
        animating: false,
    };
}

/// Samples any [`ZealMarkMode`] at `elapsed` since animation start.
///
/// Always returns [`MarkFrame::rest`] with `animating == false` when
/// `reduced_motion` is `true` or `mode == ZealMarkMode::Static`.
#[must_use]
pub fn sample_mark(
    mode: ZealMarkMode,
    elapsed: Duration,
    reduced_motion: bool,
    launch_layout: Option<LaunchLayout>,
) -> MarkFrame {
    if reduced_motion {
        return MarkFrame::rest();
    }
    match mode {
        ZealMarkMode::Static => MarkFrame::rest(),
        ZealMarkMode::Relay => sample_relay(elapsed, false),
        ZealMarkMode::Breathe => sample_breathe(elapsed, false),
        ZealMarkMode::Launch => sample_launch(elapsed, false, launch_layout),
    }
}

/// Samples the **Relay** thinking loop at `elapsed`.
///
/// Left, center, and right subpaths begin at 0, 240, and 480 ms (once) and each
/// repeats every 1500 ms: 0.44 at 0%, 1.0 at 30%, 0.44 at 68%..100% with CSS
/// `ease-in-out` between keyframes.
#[must_use]
pub fn sample_relay(elapsed: Duration, reduced_motion: bool) -> MarkFrame {
    if reduced_motion {
        return MarkFrame::rest();
    }
    let period_ms = RELAY_PERIOD.as_secs_f64() * 1000.0;
    let segments = std::array::from_fn(|idx| {
        let delay = RELAY_DELAYS[idx];
        let opacity = if elapsed < delay {
            RELAY_MIN_OPACITY
        } else {
            let local_ms = (elapsed - delay).as_secs_f64() * 1000.0;
            let phase = (local_ms.rem_euclid(period_ms) / period_ms) as f32;
            relay_opacity_at_phase(phase)
        };
        SegmentPose {
            opacity,
            ..SegmentPose::REST
        }
    });
    MarkFrame {
        scale: 1.0,
        offset_px: [0.0, 0.0],
        opacity: 1.0,
        segments,
        animating: true,
    }
}

#[must_use]
fn relay_opacity_at_phase(phase: f32) -> f32 {
    let p = phase.clamp(0.0, 1.0);
    if p < RELAY_PEAK_OFFSET {
        let k = ease_in_out(p / RELAY_PEAK_OFFSET);
        lerp_f32(RELAY_MIN_OPACITY, 1.0, k)
    } else if p < RELAY_RETURN_OFFSET {
        let k = ease_in_out((p - RELAY_PEAK_OFFSET) / (RELAY_RETURN_OFFSET - RELAY_PEAK_OFFSET));
        lerp_f32(1.0, RELAY_MIN_OPACITY, k)
    } else {
        RELAY_MIN_OPACITY
    }
}

/// Samples the **Breathe** loading loop at `elapsed`.
///
/// Whole mark cycles every 2500 ms from `(scale = 0.92, opacity = 0.58)` at 0%
/// and 100% to `(scale = 1.0, opacity = 1.0)` at 48% using CSS `ease-in-out`.
#[must_use]
pub fn sample_breathe(elapsed: Duration, reduced_motion: bool) -> MarkFrame {
    if reduced_motion {
        return MarkFrame::rest();
    }
    let period_ms = BREATHE_PERIOD.as_secs_f64() * 1000.0;
    let phase = ((elapsed.as_secs_f64() * 1000.0).rem_euclid(period_ms) / period_ms) as f32;
    let k = if phase < BREATHE_PEAK_OFFSET {
        ease_in_out(phase / BREATHE_PEAK_OFFSET)
    } else {
        1.0 - ease_in_out((phase - BREATHE_PEAK_OFFSET) / (1.0 - BREATHE_PEAK_OFFSET))
    };
    MarkFrame {
        scale: lerp_f32(BREATHE_MIN_SCALE, 1.0, k),
        offset_px: [0.0, 0.0],
        opacity: lerp_f32(BREATHE_MIN_OPACITY, 1.0, k),
        segments: [SegmentPose::REST; 3],
        animating: true,
    }
}

/// Samples the **First Launch v2** monochrome entrance at `elapsed`.
///
/// - `0..230 ms`: blank canvas (`opacity = 0.0`, `animating = true`).
/// - `230..770 ms`: zoom from `0.75` through `1.035` (at eased offset `0.65`) to `1.0`,
///   fading opacity `0.0 → 1.0` by offset `0.65`, using [`LAUNCH_ZOOM_CURVE`].
/// - `230 / 340 / 450 ms` (+ `620 ms` each): left, center, and right subpaths assemble
///   around `(128, 128)` from `(-48, 12) / -12°`, `(0, -32) / +12°`, `(48, 12) / +12°`,
///   fading `0.0 → 1.0`, using [`LAUNCH_DEFAULT_CURVE`].
/// - `1090..1650 ms`: shrink and translate from the window center (`large_box_px`) to
///   the resting 62 px box using [`LAUNCH_DOCK_CURVE`].
/// - `>= 1650 ms`: settled at [`MarkFrame::rest`] with `animating = false`.
#[must_use]
pub fn sample_launch(
    elapsed: Duration,
    reduced_motion: bool,
    layout: Option<LaunchLayout>,
) -> MarkFrame {
    if reduced_motion || elapsed >= LAUNCH_MARK_SETTLE {
        return MarkFrame::rest();
    }

    // Whole-SVG zoom/fade-in: 230..770 ms with effect easing (0.2, 0.78, 0.26, 1).
    let zoom_t = segment_progress(elapsed, LAUNCH_ZOOM_START, LAUNCH_ZOOM_DURATION);
    let zoom_p = LAUNCH_ZOOM_CURVE.sample(zoom_t);
    let (svg_scale, svg_opacity) = if zoom_p <= 0.65 {
        let local = zoom_p / 0.65;
        (lerp_f32(0.75, 1.035, local), local)
    } else {
        let local = (zoom_p - 0.65) / 0.35;
        (lerp_f32(1.035, 1.0, local), 1.0)
    };

    // Per-path assembly: 230, 340, 450 ms for 620 ms each with (0.2, 0.75, 0.22, 1).
    let segments = std::array::from_fn(|idx| {
        let t = segment_progress(elapsed, LAUNCH_PATH_STARTS[idx], LAUNCH_PATH_DURATION);
        let p = LAUNCH_DEFAULT_CURVE.sample(t);
        let init_off = LAUNCH_PATH_INITIAL_OFFSETS_SVG[idx];
        let init_rot = LAUNCH_PATH_INITIAL_ROTATIONS_DEG[idx];
        SegmentPose {
            translate_svg: [lerp_f32(init_off[0], 0.0, p), lerp_f32(init_off[1], 0.0, p)],
            rotate_deg: lerp_f32(init_rot, 0.0, p),
            opacity: p.clamp(0.0, 1.0),
        }
    });

    // Outer container center-to-final dock: 1090..1650 ms with (0.68, 0, 0.17, 1).
    let (dock_scale, dock_offset) = match layout {
        Some(layout) => {
            let dock_t = segment_progress(elapsed, LAUNCH_DOCK_START, LAUNCH_DOCK_DURATION);
            let dock_p = LAUNCH_DOCK_CURVE.sample(dock_t);
            let init_scale = layout.initial_dock_scale();
            let init_offset = layout.initial_center_offset_px();
            (
                lerp_f32(init_scale, 1.0, dock_p),
                [
                    lerp_f32(init_offset[0], 0.0, dock_p),
                    lerp_f32(init_offset[1], 0.0, dock_p),
                ],
            )
        }
        None => (1.0, [0.0, 0.0]),
    };

    MarkFrame {
        scale: dock_scale * svg_scale,
        offset_px: dock_offset,
        opacity: svg_opacity.clamp(0.0, 1.0),
        segments,
        animating: true,
    }
}

/// Samples a staggered Launch v2 welcome content element (`index` in `0..5`).
///
/// Each item starts at `1650 + index * 95 ms`, lasts `485 ms`, fades `0 → 1`,
/// and rises `10 px` using [`LAUNCH_DEFAULT_CURVE`].
#[must_use]
pub fn sample_launch_content(
    elapsed: Duration,
    index: usize,
    reduced_motion: bool,
) -> LaunchContentPose {
    if reduced_motion {
        return LaunchContentPose::REST;
    }
    let start = LAUNCH_CONTENT_START + LAUNCH_CONTENT_STAGGER.saturating_mul(index as u32);
    if elapsed >= start + LAUNCH_CONTENT_DURATION {
        return LaunchContentPose::REST;
    }
    let t = segment_progress(elapsed, start, LAUNCH_CONTENT_DURATION);
    let p = LAUNCH_DEFAULT_CURVE.sample(t);
    LaunchContentPose {
        opacity: p.clamp(0.0, 1.0),
        translate_y_px: lerp_f32(LAUNCH_CONTENT_RISE_PX, 0.0, p),
        animating: true,
    }
}

/// Returns whether GPUI should schedule another animation frame for this mark.
///
/// Returns `false` whenever the frame is settled/static, the mark is hidden,
/// or its layout bounds are empty.
#[must_use]
pub const fn should_request_frame(
    frame: &MarkFrame,
    visible: bool,
    has_nonempty_bounds: bool,
) -> bool {
    frame.animating && visible && has_nonempty_bounds
}

/// Optional stateful controller for callers that want lifecycle helpers such as
/// mid-loop smooth transition to rest or instant Escape/resize settlement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ZealMarkState {
    driver: MarkDriver,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum MarkDriver {
    Static,
    Active {
        mode: ZealMarkMode,
        started_at: Instant,
    },
    Settling {
        from: MarkFrame,
        started_at: Instant,
        duration: Duration,
    },
}

impl Default for ZealMarkState {
    fn default() -> Self {
        Self::static_rest()
    }
}

impl ZealMarkState {
    /// Creates a settled static state that requests zero frames.
    #[must_use]
    pub const fn static_rest() -> Self {
        Self {
            driver: MarkDriver::Static,
        }
    }

    /// Starts `mode` anchored at `now`.
    #[must_use]
    pub const fn start(mode: ZealMarkMode, now: Instant) -> Self {
        match mode {
            ZealMarkMode::Static => Self::static_rest(),
            other => Self {
                driver: MarkDriver::Active {
                    mode: other,
                    started_at: now,
                },
            },
        }
    }

    /// Active motion mode (`Static` while resting or settling to rest).
    #[must_use]
    pub const fn mode(&self) -> ZealMarkMode {
        match self.driver {
            MarkDriver::Static | MarkDriver::Settling { .. } => ZealMarkMode::Static,
            MarkDriver::Active { mode, .. } => mode,
        }
    }

    /// Transitions smoothly from the current pose to [`MarkFrame::rest`] over
    /// [`SETTLE_TO_REST_DURATION`] (or snaps immediately when `reduced_motion` is `true`).
    pub fn transition_to_rest(
        &mut self,
        now: Instant,
        reduced_motion: bool,
        launch_layout: Option<LaunchLayout>,
    ) {
        if reduced_motion || matches!(self.driver, MarkDriver::Static) {
            self.driver = MarkDriver::Static;
            return;
        }
        let from = self.sample_at(now, false, launch_layout);
        if !from.animating && from == MarkFrame::rest() {
            self.driver = MarkDriver::Static;
            return;
        }
        self.driver = MarkDriver::Settling {
            from,
            started_at: now,
            duration: SETTLE_TO_REST_DURATION,
        };
    }

    /// Immediately settles to [`MarkFrame::rest`] (e.g. on Escape, window resize,
    /// or cancellation) so no further animation frames are requested.
    pub fn settle_immediately(&mut self) {
        self.driver = MarkDriver::Static;
    }

    /// Returns `true` while this controller needs further animation frames at `now`.
    #[must_use]
    pub fn is_animating(&self, now: Instant, reduced_motion: bool) -> bool {
        if reduced_motion {
            return false;
        }
        match self.driver {
            MarkDriver::Static => false,
            MarkDriver::Active {
                mode: ZealMarkMode::Static,
                ..
            } => false,
            MarkDriver::Active {
                mode: ZealMarkMode::Relay | ZealMarkMode::Breathe,
                ..
            } => true,
            MarkDriver::Active {
                mode: ZealMarkMode::Launch,
                started_at,
            } => now.saturating_duration_since(started_at) < LAUNCH_MARK_SETTLE,
            MarkDriver::Settling {
                started_at,
                duration,
                ..
            } => now.saturating_duration_since(started_at) < duration,
        }
    }

    /// Clears finished one-shot / settle timers once complete at `now`.
    pub fn settle_if_done(&mut self, now: Instant) {
        match self.driver {
            MarkDriver::Active {
                mode: ZealMarkMode::Launch,
                started_at,
            } if now.saturating_duration_since(started_at) >= LAUNCH_MARK_SETTLE => {
                self.driver = MarkDriver::Static;
            }
            MarkDriver::Settling {
                started_at,
                duration,
                ..
            } if now.saturating_duration_since(started_at) >= duration => {
                self.driver = MarkDriver::Static;
            }
            _ => {}
        }
    }

    /// Evaluates the current [`MarkFrame`] at `now`.
    #[must_use]
    pub fn sample_at(
        &self,
        now: Instant,
        reduced_motion: bool,
        launch_layout: Option<LaunchLayout>,
    ) -> MarkFrame {
        if reduced_motion {
            return MarkFrame::rest();
        }
        match self.driver {
            MarkDriver::Static => MarkFrame::rest(),
            MarkDriver::Active { mode, started_at } => {
                let elapsed = now.saturating_duration_since(started_at);
                sample_mark(mode, elapsed, false, launch_layout)
            }
            MarkDriver::Settling {
                from,
                started_at,
                duration,
            } => {
                let elapsed = now.saturating_duration_since(started_at);
                if duration.is_zero() || elapsed >= duration {
                    return MarkFrame::rest();
                }
                let t = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
                let eased = ease_out_cubic(t);
                MarkFrame::lerp(&from, &MarkFrame::rest(), eased, true)
            }
        }
    }
}

/// Reusable GPUI element rendering the animated (or static) Zeal mark.
///
/// Reserves a fixed square box (`size_px × size_px`) and paints the three
/// crossing-arc subpaths directly via [`gpui::PathBuilder`] in monochrome
/// theme foreground.
#[derive(Debug, Clone, Copy)]
pub struct ZealMark {
    state: ZealMarkState,
    size_px: f32,
    color: u32,
    reduced_motion: bool,
    visible: bool,
    settled: bool,
    fixed_now: Option<Instant>,
    launch_layout: Option<LaunchLayout>,
}

impl ZealMark {
    /// Creates a static resting Zeal mark in a fixed `size_px × size_px` box.
    #[must_use]
    pub const fn rest(size_px: f32) -> Self {
        Self {
            state: ZealMarkState::static_rest(),
            size_px,
            color: DEFAULT_FOREGROUND_RGBA,
            reduced_motion: false,
            visible: true,
            settled: true,
            fixed_now: None,
            launch_layout: None,
        }
    }

    /// Creates a **Relay** (thinking) mark in a 21 px box anchored at `started_at`.
    #[must_use]
    pub const fn relay(started_at: Instant) -> Self {
        Self {
            state: ZealMarkState::start(ZealMarkMode::Relay, started_at),
            size_px: RELAY_SIZE_PX,
            color: DEFAULT_FOREGROUND_RGBA,
            reduced_motion: false,
            visible: true,
            settled: false,
            fixed_now: None,
            launch_layout: None,
        }
    }

    /// Convenience for chat thinking rows: animates **Relay** while `active` is
    /// `true` and `started_at` is `Some`, otherwise renders a static 21 px mark
    /// without requesting frames.
    #[must_use]
    pub const fn relay_when(active: bool, started_at: Option<Instant>) -> Self {
        match (active, started_at) {
            (true, Some(t)) => Self::relay(t),
            _ => Self::rest(RELAY_SIZE_PX),
        }
    }

    /// Creates a **Breathe** (loading) mark in a 74 px box anchored at `started_at`.
    #[must_use]
    pub const fn breathe(started_at: Instant) -> Self {
        Self {
            state: ZealMarkState::start(ZealMarkMode::Breathe, started_at),
            size_px: BREATHE_SIZE_PX,
            color: DEFAULT_FOREGROUND_RGBA,
            reduced_motion: false,
            visible: true,
            settled: false,
            fixed_now: None,
            launch_layout: None,
        }
    }

    /// Convenience for loading states: animates **Breathe** while `active` is
    /// `true` and `started_at` is `Some`, otherwise renders a static 74 px mark
    /// without requesting frames.
    #[must_use]
    pub const fn breathe_when(active: bool, started_at: Option<Instant>) -> Self {
        match (active, started_at) {
            (true, Some(t)) => Self::breathe(t),
            _ => Self::rest(BREATHE_SIZE_PX),
        }
    }

    /// Creates a **Launch v2** (first-run) mark settling into a 62 px box.
    ///
    /// Unless overridden with [`Self::launch_layout`], the center-to-final dock
    /// trajectory is computed automatically from the window viewport and the
    /// mark's laid-out GPUI bounds.
    #[must_use]
    pub const fn launch(started_at: Instant) -> Self {
        Self {
            state: ZealMarkState::start(ZealMarkMode::Launch, started_at),
            size_px: LAUNCH_FINAL_SIZE_PX,
            color: DEFAULT_FOREGROUND_RGBA,
            reduced_motion: false,
            visible: true,
            settled: false,
            fixed_now: None,
            launch_layout: None,
        }
    }

    /// Creates a mark driven by a [`ZealMarkState`] controller.
    #[must_use]
    pub const fn from_state(state: ZealMarkState) -> Self {
        Self {
            size_px: state.mode().default_size_px(),
            state,
            color: DEFAULT_FOREGROUND_RGBA,
            reduced_motion: false,
            visible: true,
            settled: false,
            fixed_now: None,
            launch_layout: None,
        }
    }

    /// Sets the fixed square layout box side length in logical pixels.
    #[must_use]
    pub const fn size_px(mut self, size_px: f32) -> Self {
        self.size_px = size_px;
        self
    }

    /// Sets the monochrome packed `0xRRGGBBAA` color token.
    #[must_use]
    pub const fn color(mut self, packed_rgba: u32) -> Self {
        self.color = packed_rgba;
        self
    }

    /// Tints the mark with the monochrome theme foreground (`tokens.text_primary`).
    #[must_use]
    pub const fn foreground(mut self, tokens: &ThemeTokens) -> Self {
        self.color = tokens.text_primary;
        self
    }

    /// Enables or disables the reduced-motion static fallback.
    #[must_use]
    pub const fn reduced_motion(mut self, reduced_motion: bool) -> Self {
        self.reduced_motion = reduced_motion;
        self
    }

    /// Marks the element hidden (`false`) so it skips painting and requests no frames.
    #[must_use]
    pub const fn visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    /// Forces immediate settlement to the static resting mark (no frame requests).
    #[must_use]
    pub const fn settled(mut self, settled: bool) -> Self {
        self.settled = settled;
        self
    }

    /// Pins evaluation to a deterministic `Instant` (disables automatic frame requests).
    #[must_use]
    pub const fn at(mut self, now: Instant) -> Self {
        self.fixed_now = Some(now);
        self
    }

    /// Overrides the Launch v2 viewport/destination geometry instead of measuring GPUI bounds.
    #[must_use]
    pub const fn launch_layout(mut self, layout: LaunchLayout) -> Self {
        self.launch_layout = Some(layout);
        self
    }
}

impl IntoElement for ZealMark {
    type Element = gpui::Div;

    fn into_element(self) -> Self::Element {
        let size_px = self.size_px.max(0.0);
        let mark = self;
        div().w(px(size_px)).h(px(size_px)).flex_shrink_0().child(
            canvas(
                |_bounds, _window, _cx| {},
                move |bounds: Bounds<Pixels>, _, window, _cx| {
                    if !mark.visible {
                        return;
                    }
                    let width = f32::from(bounds.size.width);
                    let height = f32::from(bounds.size.height);
                    let box_size = width.min(height);
                    if !box_size.is_finite() || box_size <= 0.0 {
                        return;
                    }

                    let center = bounds.center();
                    let center_px = [f32::from(center.x), f32::from(center.y)];
                    let launch_layout = mark.launch_layout.or_else(|| {
                        if mark.state.mode() == ZealMarkMode::Launch {
                            let vp = window.viewport_size();
                            Some(LaunchLayout {
                                viewport_px: [f32::from(vp.width), f32::from(vp.height)],
                                final_center_px: center_px,
                                final_size_px: box_size,
                            })
                        } else {
                            None
                        }
                    });

                    let now = mark.fixed_now.unwrap_or_else(Instant::now);
                    let frame = if mark.settled || mark.reduced_motion {
                        MarkFrame::rest()
                    } else {
                        mark.state.sample_at(now, false, launch_layout)
                    };

                    let painted_rect = painted_bounds_px(center_px, box_size, &frame);
                    let mask = window.content_mask().bounds;
                    let mask_rect = [
                        f32::from(mask.left()),
                        f32::from(mask.top()),
                        f32::from(mask.right()),
                        f32::from(mask.bottom()),
                    ];
                    if !rects_intersect(painted_rect, mask_rect) {
                        return;
                    }

                    let base_alpha = f32::from((mark.color & 0xFF) as u8) / 255.0;
                    let scale_factor = window.scale_factor();

                    for segment in ZealMarkSegment::ALL {
                        let eff_alpha = frame.effective_opacity(segment);
                        if eff_alpha <= 0.001 {
                            continue;
                        }
                        if let Some(path) =
                            build_segment_path(segment, &frame, center_px, box_size, scale_factor)
                        {
                            let packed = with_packed_alpha(mark.color, base_alpha * eff_alpha);
                            window.paint_path(path, ThemeTokens::color(packed));
                        }
                    }

                    if mark.fixed_now.is_none() && should_request_frame(&frame, mark.visible, true)
                    {
                        window.request_animation_frame();
                    }
                },
            )
            .size_full(),
        )
    }
}

/// Builds a filled [`gpui::Path`] for `segment` transformed by `frame` into
/// window logical pixel coordinates.
#[must_use]
pub fn build_segment_path(
    segment: ZealMarkSegment,
    frame: &MarkFrame,
    box_center_px: [f32; 2],
    box_size_px: f32,
    scale_factor: f32,
) -> Option<Path<Pixels>> {
    let svg_to_px = (box_size_px / VIEWBOX_SIZE) * frame.scale;
    if !svg_to_px.is_finite() || svg_to_px <= 0.0 {
        return None;
    }

    let seg = frame.segments[segment.index()];
    let tolerance = (0.08 / scale_factor.max(1.0)).max(0.02);
    let mut builder = PathBuilder::fill().with_style(PathStyle::Fill(
        FillOptions::default().with_tolerance(tolerance),
    ));

    add_segment_svg_geometry(&mut builder, segment);

    // Match CSS: path transform-origin (128, 128), translate(tx, ty) rotate(deg),
    // then whole-SVG scale around center, then dock translation into window pixels.
    builder.translate(point(px(-VIEWBOX_CENTER), px(-VIEWBOX_CENTER)));
    if seg.rotate_deg.abs() > 1e-4 {
        builder.rotate(seg.rotate_deg);
    }
    if seg.translate_svg[0].abs() > 1e-4 || seg.translate_svg[1].abs() > 1e-4 {
        builder.translate(point(px(seg.translate_svg[0]), px(seg.translate_svg[1])));
    }
    builder.scale(svg_to_px);
    builder.translate(point(
        px(box_center_px[0] + frame.offset_px[0]),
        px(box_center_px[1] + frame.offset_px[1]),
    ));

    builder.build().ok()
}

/// Emits the exact 256 × 256 SVG subpath commands from `assets/brand/zeal-mark-light.svg`
/// in **left, center, right** order.
fn add_segment_svg_geometry(builder: &mut PathBuilder, segment: ZealMarkSegment) {
    match segment {
        ZealMarkSegment::Left => {
            // M16.00 123.36 L54.44 84.92
            // A104.03 104.03 0 0 0 77.00 102.03
            // A169.64 169.64 0 0 0 78.40 161.79
            // A158.39 158.39 0 0 1 16.00 123.36 Z
            builder.move_to(point(px(16.00), px(123.36)));
            builder.line_to(point(px(54.44), px(84.92)));
            builder.arc_to(
                point(px(104.03), px(104.03)),
                px(0.0),
                false,
                false,
                point(px(77.00), px(102.03)),
            );
            builder.arc_to(
                point(px(169.64), px(169.64)),
                px(0.0),
                false,
                false,
                point(px(78.40), px(161.79)),
            );
            builder.arc_to(
                point(px(158.39), px(158.39)),
                px(0.0),
                false,
                true,
                point(px(16.00), px(123.36)),
            );
            builder.close();
        }
        ZealMarkSegment::Center => {
            // M132.64 240.00
            // A158.39 158.39 0 0 1 132.64 16.00
            // L171.08 54.44
            // A104.03 104.03 0 0 0 171.08 201.56 Z
            builder.move_to(point(px(132.64), px(240.00)));
            builder.arc_to(
                point(px(158.39), px(158.39)),
                px(0.0),
                false,
                true,
                point(px(132.64), px(16.00)),
            );
            builder.line_to(point(px(171.08), px(54.44)));
            builder.arc_to(
                point(px(104.03), px(104.03)),
                px(0.0),
                false,
                false,
                point(px(171.08), px(201.56)),
            );
            builder.close();
        }
        ZealMarkSegment::Right => {
            // M153.19 112.30
            // A104.03 104.03 0 0 0 201.56 84.92
            // L240.00 123.36
            // A158.39 158.39 0 0 1 160.19 166.45
            // A92.79 92.79 0 0 1 153.19 112.30 Z
            builder.move_to(point(px(153.19), px(112.30)));
            builder.arc_to(
                point(px(104.03), px(104.03)),
                px(0.0),
                false,
                false,
                point(px(201.56), px(84.92)),
            );
            builder.line_to(point(px(240.00), px(123.36)));
            builder.arc_to(
                point(px(158.39), px(158.39)),
                px(0.0),
                false,
                true,
                point(px(160.19), px(166.45)),
            );
            builder.arc_to(
                point(px(92.79), px(92.79)),
                px(0.0),
                false,
                true,
                point(px(153.19), px(112.30)),
            );
            builder.close();
        }
    }
}

#[inline]
fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn segment_progress(elapsed: Duration, start: Duration, duration: Duration) -> f32 {
    if elapsed <= start || duration.is_zero() {
        return 0.0;
    }
    let rel = elapsed - start;
    if rel >= duration {
        return 1.0;
    }
    (rel.as_secs_f64() / duration.as_secs_f64()).clamp(0.0, 1.0) as f32
}

/// Conservative painted axis-aligned bounding box `[left, top, right, bottom]` in
/// window pixels, used to cull offscreen marks and stop requesting frames when hidden.
#[must_use]
fn painted_bounds_px(box_center_px: [f32; 2], box_size_px: f32, frame: &MarkFrame) -> [f32; 4] {
    let has_assembly = frame.segments.iter().any(|s| {
        s.translate_svg[0].abs() > 1e-4
            || s.translate_svg[1].abs() > 1e-4
            || s.rotate_deg.abs() > 1e-4
    });
    let extra_svg = if has_assembly {
        LAUNCH_MAX_ASSEMBLY_MARGIN_SVG
    } else {
        0.0
    };
    let half = ((VIEWBOX_CENTER + extra_svg) / VIEWBOX_SIZE) * box_size_px * frame.scale.max(0.0);
    let cx = box_center_px[0] + frame.offset_px[0];
    let cy = box_center_px[1] + frame.offset_px[1];
    [cx - half, cy - half, cx + half, cy + half]
}

#[inline]
fn rects_intersect(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32, eps: f32) {
        assert!(
            (a - b).abs() <= eps,
            "expected {a} to be within {eps} of {b} (diff = {})",
            (a - b).abs()
        );
    }

    #[test]
    fn relay_matches_keyframe_timings_stagger_and_single_initial_delay() {
        // At t = 0 ms, all three paths start at the 0.44 valley.
        let f0 = sample_relay(Duration::from_millis(0), false);
        assert!(f0.animating);
        assert_eq!(f0.scale, 1.0);
        assert_eq!(f0.offset_px, [0.0, 0.0]);
        for seg in ZealMarkSegment::ALL {
            approx(f0.effective_opacity(seg), RELAY_MIN_OPACITY, 1e-4);
        }

        // Left peaks at 30% of 1500 ms = 450 ms; center is rising; right hasn't started yet.
        let f450 = sample_relay(Duration::from_millis(450), false);
        approx(f450.effective_opacity(ZealMarkSegment::Left), 1.0, 1e-4);
        let mid_c = f450.effective_opacity(ZealMarkSegment::Center);
        assert!(mid_c > RELAY_MIN_OPACITY && mid_c < 1.0);
        approx(
            f450.effective_opacity(ZealMarkSegment::Right),
            RELAY_MIN_OPACITY,
            1e-4,
        );

        // Center peaks at 240 + 450 = 690 ms; right peaks at 480 + 450 = 930 ms.
        let f690 = sample_relay(Duration::from_millis(690), false);
        approx(f690.effective_opacity(ZealMarkSegment::Center), 1.0, 1e-4);
        let f930 = sample_relay(Duration::from_millis(930), false);
        approx(f930.effective_opacity(ZealMarkSegment::Right), 1.0, 1e-4);

        // Return to 0.44 at 68% = 1020 ms and holds through 100% = 1500 ms.
        for ms in [1020_u64, 1250, 1499] {
            let f = sample_relay(Duration::from_millis(ms), false);
            approx(
                f.effective_opacity(ZealMarkSegment::Left),
                RELAY_MIN_OPACITY,
                1e-4,
            );
        }

        // Initial delay runs once: subsequent peaks occur every exact 1500 ms.
        let f_cycle2_left = sample_relay(Duration::from_millis(450 + 1500), false);
        approx(
            f_cycle2_left.effective_opacity(ZealMarkSegment::Left),
            1.0,
            1e-4,
        );
        let f_cycle2_center = sample_relay(Duration::from_millis(690 + 1500), false);
        approx(
            f_cycle2_center.effective_opacity(ZealMarkSegment::Center),
            1.0,
            1e-4,
        );
        let f_cycle2_right = sample_relay(Duration::from_millis(930 + 1500), false);
        approx(
            f_cycle2_right.effective_opacity(ZealMarkSegment::Right),
            1.0,
            1e-4,
        );
    }

    #[test]
    fn breathe_matches_period_peak_at_48_percent_and_whole_mark_symmetry() {
        let f0 = sample_breathe(Duration::from_millis(0), false);
        assert!(f0.animating);
        approx(f0.scale, BREATHE_MIN_SCALE, 1e-4);
        approx(f0.opacity, BREATHE_MIN_OPACITY, 1e-4);
        assert_eq!(f0.segments, [SegmentPose::REST; 3]);

        // 48% of 2500 ms = 1200 ms -> full scale and full opacity.
        let f_peak = sample_breathe(Duration::from_millis(1200), false);
        approx(f_peak.scale, 1.0, 1e-4);
        approx(f_peak.opacity, 1.0, 1e-4);

        // Midpoint of inhale (600 ms) is halfway via symmetric ease-in-out.
        let f_inhale = sample_breathe(Duration::from_millis(600), false);
        approx(f_inhale.scale, 0.5 * (BREATHE_MIN_SCALE + 1.0), 1e-3);
        approx(f_inhale.opacity, 0.5 * (BREATHE_MIN_OPACITY + 1.0), 1e-3);

        // Returns to 0.92 / 0.58 at 2500 ms (start of cycle 2).
        let f_wrap = sample_breathe(Duration::from_millis(2500), false);
        approx(f_wrap.scale, BREATHE_MIN_SCALE, 1e-4);
        approx(f_wrap.opacity, BREATHE_MIN_OPACITY, 1e-4);
    }

    #[test]
    fn launch_v2_matches_milestones_at_0_770_1090_1650_and_2515_ms() {
        let layout = LaunchLayout {
            viewport_px: [1280.0, 800.0],
            final_center_px: [640.0, 260.0],
            final_size_px: LAUNCH_FINAL_SIZE_PX,
        };
        // min(1280*0.47=601.6, 800*0.32=256.0, 260.0) = 256.0
        approx(layout.large_box_px(), 256.0, 1e-3);
        let init_dock_scale = 256.0 / LAUNCH_FINAL_SIZE_PX;

        // 0 ms: blank canvas, centered in viewport, segments at initial offsets/rotations.
        let f0 = sample_launch(Duration::from_millis(0), false, Some(layout));
        assert!(f0.animating);
        approx(f0.opacity, 0.0, 1e-4);
        approx(f0.scale, init_dock_scale * 0.75, 1e-3);
        approx(f0.offset_px[0], 0.0, 1e-3);
        approx(f0.offset_px[1], 140.0, 1e-3);
        assert_eq!(f0.segments[0].translate_svg, [-48.0, 12.0]);
        assert_eq!(f0.segments[0].rotate_deg, -12.0);
        assert_eq!(f0.segments[1].translate_svg, [0.0, -32.0]);
        assert_eq!(f0.segments[1].rotate_deg, 12.0);
        assert_eq!(f0.segments[2].translate_svg, [48.0, 12.0]);
        assert_eq!(f0.segments[2].rotate_deg, 12.0);
        for seg in ZealMarkSegment::ALL {
            approx(f0.effective_opacity(seg), 0.0, 1e-4);
        }

        // During 230..770 ms, zoom overshoots above 1.0 (peaking at 1.035 * dock_scale).
        let max_zoom_scale = (230..=770)
            .step_by(5)
            .map(|ms| sample_launch(Duration::from_millis(ms), false, Some(layout)).scale)
            .fold(0.0_f32, f32::max);
        approx(max_zoom_scale, init_dock_scale * 1.035, 0.02);

        // 770 ms: zoom settled to 1.0 (dock still centered); segments still finishing assembly.
        let f770 = sample_launch(Duration::from_millis(770), false, Some(layout));
        assert!(f770.animating);
        approx(f770.opacity, 1.0, 1e-4);
        approx(f770.scale, init_dock_scale, 1e-3);
        assert!(f770.segments[0].opacity > f770.segments[1].opacity);
        assert!(f770.segments[1].opacity > f770.segments[2].opacity);

        // 1090 ms: all three segments assembled at rest; dock transition about to start.
        let f1090 = sample_launch(Duration::from_millis(1090), false, Some(layout));
        assert!(f1090.animating);
        approx(f1090.scale, init_dock_scale, 1e-3);
        approx(f1090.offset_px[1], 140.0, 1e-3);
        assert_eq!(f1090.segments, [SegmentPose::REST; 3]);

        // 1370 ms (mid-dock): scale and offset strictly between start and final.
        let f1370 = sample_launch(Duration::from_millis(1370), false, Some(layout));
        assert!(f1370.animating);
        assert!(f1370.scale > 1.0 && f1370.scale < init_dock_scale);
        assert!(f1370.offset_px[1] > 0.0 && f1370.offset_px[1] < 140.0);

        // 1650 ms: mark itself is settled at rest and stops requesting frames.
        let f1650 = sample_launch(Duration::from_millis(1650), false, Some(layout));
        assert_eq!(f1650, MarkFrame::rest());
        assert!(!f1650.animating);

        // Content stagger starts at 1650 ms and all 5 items settle by 2515 ms.
        let c0_start = sample_launch_content(Duration::from_millis(1650), 0, false);
        assert!(c0_start.animating);
        approx(c0_start.opacity, 0.0, 1e-4);
        approx(c0_start.translate_y_px, LAUNCH_CONTENT_RISE_PX, 1e-4);

        let c4_mid = sample_launch_content(Duration::from_millis(2200), 4, false);
        assert!(c4_mid.animating);
        assert!(c4_mid.opacity > 0.0 && c4_mid.opacity < 1.0);
        assert!(c4_mid.translate_y_px > 0.0 && c4_mid.translate_y_px < LAUNCH_CONTENT_RISE_PX);

        for idx in 0..LAUNCH_CONTENT_ITEM_COUNT {
            let done = sample_launch_content(LAUNCH_TOTAL_DURATION, idx, false);
            assert_eq!(done, LaunchContentPose::REST);
            assert!(!done.animating);
        }
    }

    #[test]
    fn reduced_motion_hidden_and_settled_states_stop_frame_requests() {
        for mode in [
            ZealMarkMode::Static,
            ZealMarkMode::Relay,
            ZealMarkMode::Breathe,
            ZealMarkMode::Launch,
        ] {
            let frame = sample_mark(mode, Duration::from_millis(500), true, None);
            assert_eq!(frame, MarkFrame::rest());
            assert!(!should_request_frame(&frame, true, true));
        }

        let active_relay = sample_relay(Duration::from_millis(300), false);
        assert!(should_request_frame(&active_relay, true, true));
        assert!(!should_request_frame(&active_relay, false, true));
        assert!(!should_request_frame(&active_relay, true, false));

        // State controller supports smooth transition to rest and immediate Escape/resize settle.
        let t0 = Instant::now();
        let mut state = ZealMarkState::start(ZealMarkMode::Breathe, t0);
        assert!(state.is_animating(t0, false));
        assert!(!state.is_animating(t0, true));

        // Transition to rest from t0 (scale 0.92, opacity 0.58) eases smoothly over 160 ms.
        state.transition_to_rest(t0, false, None);
        assert!(state.is_animating(t0, false));
        let mid = state.sample_at(t0 + Duration::from_millis(80), false, None);
        assert!(mid.animating);
        assert!(mid.scale > BREATHE_MIN_SCALE && mid.scale < 1.0);
        assert!(mid.opacity > BREATHE_MIN_OPACITY && mid.opacity < 1.0);

        let end = t0 + SETTLE_TO_REST_DURATION;
        assert!(!state.is_animating(end, false));
        assert_eq!(state.sample_at(end, false, None), MarkFrame::rest());
        state.settle_if_done(end);
        assert_eq!(state.mode(), ZealMarkMode::Static);

        // Escape / resize settles Launch immediately.
        let mut launch_state = ZealMarkState::start(ZealMarkMode::Launch, t0);
        assert!(launch_state.is_animating(t0 + Duration::from_millis(500), false));
        launch_state.settle_immediately();
        assert!(!launch_state.is_animating(t0 + Duration::from_millis(500), false));
        assert_eq!(
            launch_state.sample_at(t0 + Duration::from_millis(500), false, None),
            MarkFrame::rest()
        );
    }

    #[test]
    fn all_three_subpaths_tessellate_cleanly_and_match_source_svg_coordinates() {
        let light_svg = include_str!("../../../assets/brand/zeal-mark-light.svg");
        // Verify source SVG still contains the exact three subpaths we encode.
        for snippet in [
            "M16.00 123.36 L54.44 84.92 A104.03 104.03 0 0 0 77.00 102.03",
            "M132.64 240.00 A158.39 158.39 0 0 1 132.64 16.00 L171.08 54.44",
            "M153.19 112.30 A104.03 104.03 0 0 0 201.56 84.92 L240.00 123.36",
        ] {
            assert!(
                light_svg.contains(snippet),
                "assets/brand/zeal-mark-light.svg drifted from encoded geometry: {snippet}"
            );
        }

        // Verify tessellation succeeds at standard sizes and DPIs, including Launch assembly poses.
        let launch_mid = sample_launch(Duration::from_millis(500), false, None);
        for frame in [MarkFrame::rest(), launch_mid] {
            for size_px in [RELAY_SIZE_PX, LAUNCH_FINAL_SIZE_PX, BREATHE_SIZE_PX, 260.0] {
                for dpi in [1.0_f32, 1.5, 2.0] {
                    for segment in ZealMarkSegment::ALL {
                        let path =
                            build_segment_path(segment, &frame, [100.0, 100.0], size_px, dpi);
                        assert!(
                            path.is_some(),
                            "failed to tessellate {segment:?} at {size_px}px @{dpi}x"
                        );
                    }
                }
            }
        }
    }
}
