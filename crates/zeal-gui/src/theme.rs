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

/// Radii tokens (px) on a strict hierarchy:
/// - `0px` for flush top-level panes
/// - `6-8px` for controls, buttons, inputs, active nav pills
/// - `12px` for settings grouped cards & popovers
/// - `14px` for modal outer frames
/// - `18-20px` for the main composer
pub mod radius {
    pub const PANE: f32 = 0.0;
    pub const KEYCAP: f32 = 5.0;
    pub const TRIGGER: f32 = 6.0;
    pub const CONTROL: f32 = 7.0;
    pub const ROW: f32 = 7.0;
    pub const CARD: f32 = 12.0;
    pub const POPOVER: f32 = 12.0;
    pub const MODAL: f32 = 14.0;
    pub const MINI_COMPOSER: f32 = 14.0;
    pub const COMPOSER: f32 = 18.0;
}

/// Spacing tokens (px) on a 4px base grid.
pub mod space {
    pub const XS: f32 = 4.0;
    pub const SM: f32 = 8.0;
    pub const MD: f32 = 12.0;
    pub const LG: f32 = 16.0;
    pub const XL: f32 = 20.0;
    pub const XXL: f32 = 24.0;
}

/// Typography size tokens (px).
pub mod font_size {
    pub const MICRO: f32 = 10.5;
    pub const CAPTION: f32 = 11.0;
    pub const SECTION_HEADER: f32 = 11.5;
    pub const TRIGGER: f32 = 12.0;
    pub const BUTTON: f32 = 12.5;
    pub const BASE: f32 = 13.0;
    pub const COMPOSER: f32 = 14.0;
    pub const PAGE_TITLE: f32 = 20.0;
}

/// Semantic RGBA palette for the Zeal GPUI frontend.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemeTokens {
    // --- Core Surface Hierarchy (Zeron elevated charcoal scale) ---
    /// Titlebar, main left sidebar, Settings left rail (`#111112` dark).
    pub surface_chrome: u32,
    /// Center chat, right utility pane, terminal, Settings content area (`#141416` dark).
    pub surface_canvas: u32,
    /// Composer, settings grouped cards, popovers/menus, KPI cards (`#1A1A1D` dark).
    pub surface_raised: u32,
    /// Hover backgrounds, active tab fill, keycap badges, segmented track (`#222226` dark).
    pub surface_subtle: u32,
    /// Active sidebar/settings nav pill, active segmented control segment (`#2A2A2F` dark).
    pub surface_active_item: u32,
    /// Secondary action buttons at rest (`#242428` dark).
    pub surface_button_secondary: u32,
    /// Secondary action buttons on hover (`#2E2E34` dark).
    pub surface_button_secondary_hover: u32,
    /// Soft recessed search input fill (`rgba(255,255,255,0.03)` dark).
    pub surface_input_subtle: u32,

    // --- Legacy surface aliases kept synchronized with the Zeron scale ---
    pub bg_canvas: u32,
    pub bg_surface: u32,
    pub bg_surface_elevated: u32,
    pub bg_user_bubble: u32,
    pub bg_pill: u32,
    pub bg_code: u32,

    // --- Border Hierarchy ---
    /// Pane dividers and internal card row dividers (`rgba(255,255,255,0.06)` dark).
    pub border_hairline: u32,
    /// Composer outline, settings card outline, popover border, modal outer frame (`rgba(255,255,255,0.09)` dark).
    pub border_subtle: u32,
    /// Focused input outline (`rgba(255,255,255,0.16)` dark).
    pub border_focus: u32,

    // --- Text Hierarchy ---
    /// Titles, nav labels, primary values (`#ECECEF` dark — never stark `#FFFFFF`).
    pub text_primary: u32,
    /// Subtitles, descriptions, placeholders, metadata triggers (`#8E8E95` dark).
    pub text_secondary: u32,
    /// Section headers, keyboard shortcuts, timestamps, context counts, muted icons (`#5E5E66` dark).
    pub text_muted: u32,

    // --- Semantic Accent & Status ---
    /// Primary accent (`#9482F0` desaturated lavender dark).
    pub accent: u32,
    /// Translucent accent fill (`rgba(148,130,240,0.16)` dark).
    pub accent_soft: u32,
    /// Readable accent text (`#B4A7F7` dark).
    pub accent_text: u32,
    /// Soft borderless ready/success status pill background (`rgba(52,211,153,0.12)` dark).
    pub status_ready_bg: u32,
    /// Soft borderless ready/success status pill foreground (`#5ED0A5` dark).
    pub status_ready_text: u32,
    /// Soft warning badge background.
    pub status_warning_bg: u32,
    /// Soft danger badge background.
    pub status_danger_bg: u32,
    pub success: u32,
    pub warning: u32,
    pub danger: u32,

    // --- Specialized UI Tokens ---
    /// Default terminal foreground (`#DCDCE0` dark).
    pub terminal_fg: u32,
    /// Muted neutral send button background when composer is empty (`#4A4A50` dark).
    pub send_disabled_bg: u32,
    /// Muted neutral send button arrow foreground when composer is empty (`#141416` dark).
    pub send_disabled_fg: u32,
}

impl ThemeTokens {
    /// Returns the semantic color palette for `(mode, surface)`.
    /// Colors are packed `0xRRGGBBAA`.
    #[must_use]
    pub const fn for_mode(mode: ThemeMode, surface: SurfaceStyle) -> Self {
        match (mode, surface) {
            (ThemeMode::Light, SurfaceStyle::Solid) => Self {
                surface_chrome: 0xF3F3F1FF,
                surface_canvas: 0xFAFAFAFF,
                surface_raised: 0xFFFFFFFF,
                surface_subtle: 0xECECEEFF,
                surface_active_item: 0xE3E3E7FF,
                surface_button_secondary: 0xEBEBEEFF,
                surface_button_secondary_hover: 0xE0E0E5FF,
                surface_input_subtle: 0x00000008,
                bg_canvas: 0xFAFAFAFF,
                bg_surface: 0xF3F3F1FF,
                bg_surface_elevated: 0xFFFFFFFF,
                bg_user_bubble: 0xEFEFF2FF,
                bg_pill: 0xECECEEFF,
                bg_code: 0xF5F5F7FF,
                border_hairline: 0x00000012,
                border_subtle: 0x0000001A,
                border_focus: 0x00000033,
                text_primary: 0x18181BFF,
                text_secondary: 0x52525BFF,
                text_muted: 0x71717AFF,
                accent: 0x7C69E6FF,
                accent_soft: 0x7C69E624,
                accent_text: 0x624FD1FF,
                status_ready_bg: 0x10B9811F,
                status_ready_text: 0x0F7A53FF,
                status_warning_bg: 0xD977061F,
                status_danger_bg: 0xDC26261F,
                success: 0x0F7A53FF,
                warning: 0xB4690EFF,
                danger: 0xC0392BFF,
                terminal_fg: 0x242429FF,
                send_disabled_bg: 0xD4D4D8FF,
                send_disabled_fg: 0xFAFAFAFF,
            },
            (ThemeMode::Light, SurfaceStyle::Frosted) => Self {
                surface_chrome: 0xF3F3F1CC,
                surface_canvas: 0xFAFAFACC,
                surface_raised: 0xFFFFFFE6,
                surface_subtle: 0xECECEECC,
                surface_active_item: 0xE3E3E7D9,
                surface_button_secondary: 0xEBEBEED9,
                surface_button_secondary_hover: 0xE0E0E5E6,
                surface_input_subtle: 0x0000000A,
                bg_canvas: 0xFAFAFACC,
                bg_surface: 0xF3F3F1CC,
                bg_surface_elevated: 0xFFFFFFE6,
                bg_user_bubble: 0xEFEFF2DC,
                bg_pill: 0xECECEECC,
                bg_code: 0xF5F5F7DC,
                border_hairline: 0x00000014,
                border_subtle: 0x0000001F,
                border_focus: 0x00000038,
                text_primary: 0x18181BFF,
                text_secondary: 0x4A4A52FF,
                text_muted: 0x6E6E78FF,
                accent: 0x7C69E6FF,
                accent_soft: 0x7C69E629,
                accent_text: 0x624FD1FF,
                status_ready_bg: 0x10B98124,
                status_ready_text: 0x0F7A53FF,
                status_warning_bg: 0xD9770624,
                status_danger_bg: 0xDC262624,
                success: 0x0F7A53FF,
                warning: 0xAA620CFF,
                danger: 0xB93426FF,
                terminal_fg: 0x242429FF,
                send_disabled_bg: 0xD4D4D8FF,
                send_disabled_fg: 0xFAFAFAFF,
            },
            (ThemeMode::Dark, SurfaceStyle::Solid) => Self {
                surface_chrome: 0x111112FF,
                surface_canvas: 0x141416FF,
                surface_raised: 0x1A1A1DFF,
                surface_subtle: 0x222226FF,
                surface_active_item: 0x2A2A2FFF,
                surface_button_secondary: 0x242428FF,
                surface_button_secondary_hover: 0x2E2E34FF,
                surface_input_subtle: 0xFFFFFF08,
                bg_canvas: 0x141416FF,
                bg_surface: 0x111112FF,
                bg_surface_elevated: 0x1A1A1DFF,
                bg_user_bubble: 0x1E1E22FF,
                bg_pill: 0x222226FF,
                bg_code: 0x141416FF,
                border_hairline: 0xFFFFFF0F,
                border_subtle: 0xFFFFFF17,
                border_focus: 0xFFFFFF29,
                text_primary: 0xECECEFFF,
                text_secondary: 0x8E8E95FF,
                text_muted: 0x5E5E66FF,
                accent: 0x9482F0FF,
                accent_soft: 0x9482F029,
                accent_text: 0xB4A7F7FF,
                status_ready_bg: 0x34D3991F,
                status_ready_text: 0x5ED0A5FF,
                status_warning_bg: 0xE0A2431F,
                status_danger_bg: 0xE86A601F,
                success: 0x5ED0A5FF,
                warning: 0xE0A243FF,
                danger: 0xE86A60FF,
                terminal_fg: 0xDCDCE0FF,
                send_disabled_bg: 0x4A4A50FF,
                send_disabled_fg: 0x141416FF,
            },
            (ThemeMode::Dark, SurfaceStyle::Frosted) => Self {
                surface_chrome: 0x111112D4,
                surface_canvas: 0x141416D9,
                surface_raised: 0x1A1A1DE6,
                surface_subtle: 0x222226D9,
                surface_active_item: 0x2A2A2FE6,
                surface_button_secondary: 0x242428E0,
                surface_button_secondary_hover: 0x2E2E34EB,
                surface_input_subtle: 0xFFFFFF0A,
                bg_canvas: 0x141416D9,
                bg_surface: 0x111112D4,
                bg_surface_elevated: 0x1A1A1DE6,
                bg_user_bubble: 0x1E1E22E6,
                bg_pill: 0x222226D9,
                bg_code: 0x141416E0,
                border_hairline: 0xFFFFFF12,
                border_subtle: 0xFFFFFF1A,
                border_focus: 0xFFFFFF2E,
                text_primary: 0xECECEFFF,
                text_secondary: 0x94949CFF,
                text_muted: 0x65656EFF,
                accent: 0x9482F0FF,
                accent_soft: 0x9482F02E,
                accent_text: 0xB4A7F7FF,
                status_ready_bg: 0x34D39924,
                status_ready_text: 0x5ED0A5FF,
                status_warning_bg: 0xE0A24324,
                status_danger_bg: 0xE86A6024,
                success: 0x5ED0A5FF,
                warning: 0xEBB053FF,
                danger: 0xF0776EFF,
                terminal_fg: 0xDCDCE0FF,
                send_disabled_bg: 0x4A4A50FF,
                send_disabled_fg: 0x141416FF,
            },
        }
    }

    /// Returns a palette with an optional `#rrggbb` accent override applied.
    #[must_use]
    pub fn with_accent(
        mut self,
        accent_hex: &str,
        mode: ThemeMode,
        _surface: SurfaceStyle,
    ) -> Self {
        if let Some((r, g, b)) = parse_hex_rgb(accent_hex) {
            let accent = pack_rgba(r, g, b, 0xFF);
            self.accent = accent;
            self.accent_soft = pack_rgba(r, g, b, 0x29);
            self.accent_text = match mode {
                ThemeMode::Dark => blend_rgb(accent, 0xECECEFFF, 0.30, 0xFF),
                ThemeMode::Light => blend_rgb(accent, 0x18181BFF, 0.22, 0xFF),
            };
        }
        self
    }

    /// Returns a packed RGBA color for one of the 5 heatmap intensity levels (`0..=4`).
    #[must_use]
    pub fn heatmap_color(self, intensity: u8) -> u32 {
        match intensity.min(4) {
            0 => self.surface_subtle,
            1 => blend_rgb(self.surface_raised, self.accent, 0.28, 0xFF),
            2 => blend_rgb(self.surface_raised, self.accent, 0.52, 0xFF),
            3 => blend_rgb(self.surface_raised, self.accent, 0.76, 0xFF),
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

    /// Returns a 100% opaque, raised background for floating popovers so
    /// underlying chat text never bleeds through (even in Frosted mode).
    #[must_use]
    pub const fn popover_bg(self) -> u32 {
        let (r, g, b) = unpack_rgb(self.surface_raised);
        pack_rgba(r, g, b, 0xFF)
    }

    /// Returns a translucent accent tint for highlighted / selected text.
    #[must_use]
    pub const fn selection_bg(self) -> u32 {
        let (r, g, b) = unpack_rgb(self.accent);
        pack_rgba(r, g, b, 0x47)
    }

    /// Converts a packed `0xRRGGBBAA` token into a GPUI [`Rgba`] color.
    #[must_use]
    pub fn color(packed: u32) -> Rgba {
        rgba(packed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_tokens_use_elevated_charcoal_without_pure_black_voids() {
        let t = ThemeTokens::for_mode(ThemeMode::Dark, SurfaceStyle::Solid);
        assert_eq!(t.surface_chrome, 0x111112FF);
        assert_eq!(t.surface_canvas, 0x141416FF);
        assert_eq!(t.surface_raised, 0x1A1A1DFF);
        assert_eq!(t.surface_subtle, 0x222226FF);
        assert_eq!(t.surface_active_item, 0x2A2A2FFF);
        assert_eq!(t.surface_button_secondary, 0x242428FF);
        assert_eq!(t.surface_button_secondary_hover, 0x2E2E34FF);
        assert_eq!(t.border_hairline, 0xFFFFFF0F);
        assert_eq!(t.border_subtle, 0xFFFFFF17);
        assert_eq!(t.border_focus, 0xFFFFFF29);
        assert_eq!(t.text_primary, 0xECECEFFF);
        assert_eq!(t.text_secondary, 0x8E8E95FF);
        assert_eq!(t.text_muted, 0x5E5E66FF);
        assert_eq!(t.accent, 0x9482F0FF);
        assert_eq!(t.accent_soft, 0x9482F029);
        assert_eq!(t.accent_text, 0xB4A7F7FF);
        assert_eq!(t.status_ready_bg, 0x34D3991F);
        assert_eq!(t.status_ready_text, 0x5ED0A5FF);
        assert_eq!(t.popover_bg(), 0x1A1A1DFF);
    }
}
