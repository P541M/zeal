//! Smooth UI animation helpers and context-window gauge color logic.

use crate::theme::ThemeTokens;
use std::time::{Duration, Instant};

/// Standard duration for sliding pane open/close transitions.
pub const PANE_SLIDE_DURATION: Duration = Duration::from_millis(200);
/// Standard duration for popup / modal entrance transitions.
pub const POPUP_ENTER_DURATION: Duration = Duration::from_millis(160);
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
        if (self.to - target).abs() <= 0.0005 {
            if reduced_motion {
                self.from = target;
                self.started_at = None;
            }
            return;
        }
        if reduced_motion || self.duration.is_zero() {
            self.from = target;
            self.to = target;
            self.started_at = None;
            return;
        }
        self.from = self.value_at(now);
        self.to = target;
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

/// Smooth cubic ease-out curve in `0.0..=1.0`.
#[must_use]
pub fn ease_out_cubic(t: f32) -> f32 {
    let clamped = t.clamp(0.0, 1.0);
    1.0 - (1.0 - clamped).powi(3)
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
}
