//! Zeal Light/Dark and Solid/Frosted surface color tokens plus live appearance settings.

use gpui::{Rgba, WindowBackgroundAppearance, rgba};

/// Color polarity selected by the user (resolved).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ThemeMode {
    Light,
    #[default]
    Dark,
}

/// Configured theme preference supporting explicit Light/Dark or following the OS.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ThemePreference {
    Light,
    #[default]
    Dark,
    System,
}

impl ThemePreference {
    /// Parses the config string (`"dark"`, `"light"`, `"system"`).
    #[must_use]
    pub fn from_config_str(value: &str) -> Self {
        match value {
            "light" => Self::Light,
            "system" => Self::System,
            _ => Self::Dark,
        }
    }

    /// Returns the canonical `config.toml` string value.
    #[must_use]
    pub const fn as_config_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
        }
    }

    /// Resolves to a concrete [`ThemeMode`] given whether the OS is currently dark.
    #[must_use]
    pub const fn resolve(self, system_dark: bool) -> ThemeMode {
        match self {
            Self::Light => ThemeMode::Light,
            Self::Dark => ThemeMode::Dark,
            Self::System => {
                if system_dark {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                }
            }
        }
    }
}

/// Window surface style controlling opaque vs. compositor-blurred glass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SurfaceStyle {
    #[default]
    Solid,
    Frosted,
}

impl SurfaceStyle {
    /// Parses the config string (`"solid"`, `"frosted"`).
    #[must_use]
    pub fn from_config_str(value: &str) -> Self {
        match value {
            "frosted" => Self::Frosted,
            _ => Self::Solid,
        }
    }

    /// Returns the canonical `config.toml` string value.
    #[must_use]
    pub const fn as_config_str(self) -> &'static str {
        match self {
            Self::Solid => "solid",
            Self::Frosted => "frosted",
        }
    }
}

/// UI spacing density.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum UiDensity {
    #[default]
    Comfortable,
    Compact,
}

impl UiDensity {
    /// Parses the config string (`"comfortable"`, `"compact"`).
    #[must_use]
    pub fn from_config_str(value: &str) -> Self {
        match value {
            "compact" => Self::Compact,
            _ => Self::Comfortable,
        }
    }

    /// Returns the canonical `config.toml` string value.
    #[must_use]
    pub const fn as_config_str(self) -> &'static str {
        match self {
            Self::Comfortable => "comfortable",
            Self::Compact => "compact",
        }
    }

    /// Returns `true` when compact spacing is active.
    #[must_use]
    pub const fn is_compact(self) -> bool {
        matches!(self, Self::Compact)
    }
}

/// Live appearance parameters synchronized from `[appearance]` in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuiAppearance {
    pub accent_color: String,
    pub ui_font_size: u16,
    pub mono_font_size: u16,
    pub density: UiDensity,
    pub reduced_motion: bool,
}

impl Default for GuiAppearance {
    fn default() -> Self {
        Self {
            accent_color: String::new(),
            ui_font_size: 14,
            mono_font_size: 13,
            density: UiDensity::Comfortable,
            reduced_motion: false,
        }
    }
}

impl GuiAppearance {
    /// Returns the GPUI root `rem` size in pixels corresponding to `ui_font_size`.
    /// GPUI's `text_sm` is `0.875rem`, so `16.0 * (ui_font_size / 14.0)` makes
    /// `text_sm` match `ui_font_size` exactly and scales all text proportionally.
    #[must_use]
    pub fn rem_size_px(&self) -> f32 {
        let clamped = self.ui_font_size.clamp(8, 32);
        f32::from(clamped) * (16.0 / 14.0)
    }

    /// Returns the clamped monospace font size in pixels.
    #[must_use]
    pub fn mono_px(&self) -> f32 {
        f32::from(self.mono_font_size.clamp(8, 32))
    }

    /// Returns a monospace line height scaled to `mono_font_size` and `density`.
    #[must_use]
    pub fn mono_row_height_px(&self) -> f32 {
        let scale = if self.density.is_compact() {
            1.35
        } else {
            1.55
        };
        (self.mono_px() * scale).round().max(14.0)
    }
}

/// Parses `#rrggbb` into `(r, g, b)`.
#[must_use]
pub fn parse_hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let raw = hex.trim().strip_prefix('#')?;
    if raw.len() != 6 || !raw.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&raw[0..2], 16).ok()?;
    let g = u8::from_str_radix(&raw[2..4], 16).ok()?;
    let b = u8::from_str_radix(&raw[4..6], 16).ok()?;
    Some((r, g, b))
}

#[inline]
const fn pack_rgba(r: u8, g: u8, b: u8, a: u8) -> u32 {
    ((r as u32) << 24) | ((g as u32) << 16) | ((b as u32) << 8) | (a as u32)
}

#[inline]
const fn unpack_rgb(packed: u32) -> (u8, u8, u8) {
    (
        ((packed >> 24) & 0xFF) as u8,
        ((packed >> 16) & 0xFF) as u8,
        ((packed >> 8) & 0xFF) as u8,
    )
}

#[inline]
fn blend_rgb(base: u32, target: u32, weight: f32, alpha: u8) -> u32 {
    let (br, bg, bb) = unpack_rgb(base);
    let (tr, tg, tb) = unpack_rgb(target);
    let t = weight.clamp(0.0, 1.0);
    let mix = |a: u8, b: u8| -> u8 {
        ((f32::from(a) * (1.0 - t) + f32::from(b) * t)
            .round()
            .clamp(0.0, 255.0)) as u8
    };
    pack_rgba(mix(br, tr), mix(bg, tg), mix(bb, tb), alpha)
}

/// Semantic RGBA palette for the Zeal GPUI frontend.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemeTokens {
    /// Outer window frame, titlebar, and left sidebar chrome tone.
    pub bg_chrome: u32,
    pub bg_canvas: u32,
    pub bg_surface: u32,
    pub bg_surface_elevated: u32,
    pub bg_user_bubble: u32,
    pub bg_pill: u32,
    pub bg_code: u32,
    /// Ultra-subtle whisper edge for cards and inset panes.
    pub border_hairline: u32,
    /// Slightly crisper edge for floating popovers, inputs, and composer.
    pub border_subtle: u32,
    /// Gentle hover tint for borderless rows.
    pub row_hover: u32,
    /// Dimmed backdrop behind modal overlays.
    pub modal_backdrop: u32,
    pub text_primary: u32,
    pub text_secondary: u32,
    pub text_muted: u32,
    pub accent: u32,
    pub accent_soft: u32,
    pub success: u32,
    pub warning: u32,
    pub danger: u32,
}

impl ThemeTokens {
    /// Returns the semantic color palette for `(mode, surface)`.
    /// Colors are packed `0xRRGGBBAA`.
    #[must_use]
    pub const fn for_mode(mode: ThemeMode, surface: SurfaceStyle) -> Self {
        match (mode, surface) {
            (ThemeMode::Light, SurfaceStyle::Solid) => Self {
                bg_chrome: 0xEFEFEDFF,
                bg_canvas: 0xF9F9F7FF,
                bg_surface: 0xFFFFFFFF,
                bg_surface_elevated: 0xF2F2EEFF,
                bg_user_bubble: 0xFAF0E8FF,
                bg_pill: 0xEAEAE5FF,
                bg_code: 0xF1F3F5FF,
                border_hairline: 0x00000010,
                border_subtle: 0x0000001A,
                row_hover: 0x00000008,
                modal_backdrop: 0x00000055,
                text_primary: 0x1A1B1EFF,
                text_secondary: 0x4A4E57FF,
                text_muted: 0x7A808AFF,
                accent: 0xE8894FFF,
                accent_soft: 0xFCECE0FF,
                success: 0x1E7E4EFF,
                warning: 0xB4690EFF,
                danger: 0xC0392BFF,
            },
            (ThemeMode::Light, SurfaceStyle::Frosted) => Self {
                bg_chrome: 0xF0F1EE9E,
                bg_canvas: 0xFAFAFCC0,
                bg_surface: 0xFFFFFFCE,
                bg_surface_elevated: 0xF2F3F0D6,
                bg_user_bubble: 0xF7EBDFDC,
                bg_pill: 0xE8E9E4CC,
                bg_code: 0xEFF2F5D9,
                border_hairline: 0x00000014,
                border_subtle: 0x0000001F,
                row_hover: 0x0000000A,
                modal_backdrop: 0x00000040,
                text_primary: 0x18191CFF,
                text_secondary: 0x444852FF,
                text_muted: 0x6F7580FF,
                accent: 0xE28247FF,
                accent_soft: 0xF9E6D8CC,
                success: 0x1B7849FF,
                warning: 0xAA620CFF,
                danger: 0xB93426FF,
            },
            (ThemeMode::Dark, SurfaceStyle::Solid) => Self {
                bg_chrome: 0x101012FF,
                bg_canvas: 0x151518FF,
                bg_surface: 0x1B1B1FFF,
                bg_surface_elevated: 0x232328FF,
                bg_user_bubble: 0x241B16FF,
                bg_pill: 0x26262CFF,
                bg_code: 0x111114FF,
                border_hairline: 0xFFFFFF0D,
                border_subtle: 0xFFFFFF14,
                row_hover: 0xFFFFFF08,
                modal_backdrop: 0x0000006E,
                text_primary: 0xECECEFFF,
                text_secondary: 0xA1A1AAFF,
                text_muted: 0x6E6E77FF,
                accent: 0xFFB380FF,
                accent_soft: 0x2E2018FF,
                success: 0x52C480FF,
                warning: 0xE0A243FF,
                danger: 0xE86A60FF,
            },
            (ThemeMode::Dark, SurfaceStyle::Frosted) => Self {
                bg_chrome: 0x0E0E1294,
                bg_canvas: 0x141418B8,
                bg_surface: 0x1C1C22C7,
                bg_surface_elevated: 0x24242BD4,
                bg_user_bubble: 0x281E18DC,
                bg_pill: 0x282830CC,
                bg_code: 0x101014CC,
                border_hairline: 0xFFFFFF14,
                border_subtle: 0xFFFFFF1F,
                row_hover: 0xFFFFFF0A,
                modal_backdrop: 0x00000059,
                text_primary: 0xF0F0F2FF,
                text_secondary: 0xACABB5FF,
                text_muted: 0x7A7A85FF,
                accent: 0xFFBE92FF,
                accent_soft: 0x35251CCC,
                success: 0x5CD08AFF,
                warning: 0xEBB053FF,
                danger: 0xF0776EFF,
            },
        }
    }

    /// Returns a palette with an optional `#rrggbb` accent override applied.
    #[must_use]
    pub fn with_accent(mut self, accent_hex: &str, mode: ThemeMode, surface: SurfaceStyle) -> Self {
        if let Some((r, g, b)) = parse_hex_rgb(accent_hex) {
            let accent = pack_rgba(r, g, b, 0xFF);
            let soft_alpha = match surface {
                SurfaceStyle::Solid => 0xFF,
                SurfaceStyle::Frosted => 0xCC,
            };
            let weight = match mode {
                ThemeMode::Light => 0.18,
                ThemeMode::Dark => 0.24,
            };
            self.accent = accent;
            self.accent_soft = blend_rgb(self.bg_surface, accent, weight, soft_alpha);
        }
        self
    }

    /// Returns a packed RGBA color for one of the 5 heatmap intensity levels (`0..=4`).
    #[must_use]
    pub fn heatmap_color(self, intensity: u8) -> u32 {
        match intensity.min(4) {
            0 => self.bg_pill,
            1 => blend_rgb(self.bg_surface_elevated, self.accent, 0.28, 0xFF),
            2 => blend_rgb(self.bg_surface_elevated, self.accent, 0.52, 0xFF),
            3 => blend_rgb(self.bg_surface_elevated, self.accent, 0.76, 0xFF),
            _ => self.accent,
        }
    }

    /// Maps `surface` to GPUI's native compositor window background mode.
    #[must_use]
    pub const fn window_background(surface: SurfaceStyle) -> WindowBackgroundAppearance {
        match surface {
            SurfaceStyle::Solid => WindowBackgroundAppearance::Opaque,
            SurfaceStyle::Frosted => WindowBackgroundAppearance::Blurred,
        }
    }

    /// Returns a 100% opaque, high-contrast background for floating popovers so
    /// underlying chat text never bleeds through (even in Frosted mode).
    #[must_use]
    pub const fn popover_bg(self) -> u32 {
        let (r, g, b) = unpack_rgb(self.bg_surface);
        let is_dark = (r as u16 + g as u16 + b as u16) < 384;
        if is_dark {
            0x1B1B1FFF
        } else {
            pack_rgba(r, g, b, 0xFF)
        }
    }

    /// Returns a translucent accent tint for highlighted / selected text.
    #[must_use]
    pub const fn selection_bg(self) -> u32 {
        let (r, g, b) = unpack_rgb(self.accent);
        pack_rgba(r, g, b, 0x59)
    }

    /// Converts a packed `0xRRGGBBAA` token into a GPUI [`Rgba`] color.
    #[must_use]
    pub fn color(packed: u32) -> Rgba {
        rgba(packed)
    }
}
