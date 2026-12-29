//! Zeal Light/Dark and Solid/Frosted surface color tokens plus live appearance settings.

use crate::fonts::{MonoFontPreset, UiFontPreset};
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

/// Built-in color theme preset supporting both Light and Dark polarities.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ThemePreset {
    #[default]
    Default,
    Catppuccin,
    Everforest,
    GruvboxMaterial,
    OnePro,
    TokyoNight,
    Nord,
    RosePine,
    Solarized,
}

impl ThemePreset {
    /// Ordered list of all built-in presets for the Settings dropdown.
    pub const ALL: [Self; 9] = [
        Self::Default,
        Self::Catppuccin,
        Self::Everforest,
        Self::GruvboxMaterial,
        Self::OnePro,
        Self::TokyoNight,
        Self::Nord,
        Self::RosePine,
        Self::Solarized,
    ];

    /// Parses the config string (`"default"`, `"catppuccin"`, `"everforest"`,
    /// `"gruvbox_material"`, `"one_pro"`, `"tokyo_night"`, `"nord"`,
    /// `"rose_pine"`, `"solarized"`).
    #[must_use]
    pub fn from_config_str(value: &str) -> Self {
        match value {
            "catppuccin" => Self::Catppuccin,
            "everforest" => Self::Everforest,
            "gruvbox_material" => Self::GruvboxMaterial,
            "one_pro" => Self::OnePro,
            "tokyo_night" => Self::TokyoNight,
            "nord" => Self::Nord,
            "rose_pine" => Self::RosePine,
            "solarized" => Self::Solarized,
            _ => Self::Default,
        }
    }

    /// Returns the canonical `config.toml` string value.
    #[must_use]
    pub const fn as_config_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Catppuccin => "catppuccin",
            Self::Everforest => "everforest",
            Self::GruvboxMaterial => "gruvbox_material",
            Self::OnePro => "one_pro",
            Self::TokyoNight => "tokyo_night",
            Self::Nord => "nord",
            Self::RosePine => "rose_pine",
            Self::Solarized => "solarized",
        }
    }

    /// Human-readable display label tuned for the active [`ThemeMode`].
    #[must_use]
    pub const fn display_name(self, mode: ThemeMode) -> &'static str {
        match (self, mode) {
            (Self::Default, ThemeMode::Dark) => "Zeal Dark",
            (Self::Default, ThemeMode::Light) => "Zeal Light",
            (Self::Catppuccin, ThemeMode::Dark) => "Catppuccin Mocha",
            (Self::Catppuccin, ThemeMode::Light) => "Catppuccin Latte",
            (Self::Everforest, ThemeMode::Dark) => "Everforest Dark",
            (Self::Everforest, ThemeMode::Light) => "Everforest Light",
            (Self::GruvboxMaterial, ThemeMode::Dark) => "Gruvbox Material Dark",
            (Self::GruvboxMaterial, ThemeMode::Light) => "Gruvbox Material Light",
            (Self::OnePro, ThemeMode::Dark) => "One Dark Pro",
            (Self::OnePro, ThemeMode::Light) => "One Light",
            (Self::TokyoNight, ThemeMode::Dark) => "Tokyo Night",
            (Self::TokyoNight, ThemeMode::Light) => "Tokyo Night Day",
            (Self::Nord, ThemeMode::Dark) => "Nord",
            (Self::Nord, ThemeMode::Light) => "Nord Light",
            (Self::RosePine, ThemeMode::Dark) => "Rosé Pine",
            (Self::RosePine, ThemeMode::Light) => "Rosé Pine Dawn",
            (Self::Solarized, ThemeMode::Dark) => "Solarized Dark",
            (Self::Solarized, ThemeMode::Light) => "Solarized Light",
        }
    }

    /// Three preview swatch colors `(chrome, canvas, accent)` for the active [`ThemeMode`].
    #[must_use]
    pub const fn preview_swatches(self, mode: ThemeMode) -> [u32; 3] {
        let t = ThemeTokens::for_preset_solid(self, mode);
        [t.surface_chrome, t.surface_canvas, t.accent]
    }
}

/// Live appearance parameters synchronized from `[appearance]` in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuiAppearance {
    pub theme_preset: ThemePreset,
    pub window_opacity: u8,
    pub accent_color: String,
    pub ui_font: UiFontPreset,
    pub mono_font: MonoFontPreset,
    pub ui_font_size: u16,
    pub mono_font_size: u16,
    pub density: UiDensity,
    pub reduced_motion: bool,
}

impl Default for GuiAppearance {
    fn default() -> Self {
        Self {
            theme_preset: ThemePreset::Default,
            window_opacity: 100,
            accent_color: String::new(),
            ui_font: UiFontPreset::default(),
            mono_font: MonoFontPreset::default(),
            ui_font_size: 14,
            mono_font_size: 13,
            density: UiDensity::Comfortable,
            reduced_motion: false,
        }
    }
}

impl GuiAppearance {
    /// Active GPUI UI font family, or `None` when using the OS default.
    #[must_use]
    pub const fn ui_font_family(&self) -> Option<&'static str> {
        self.ui_font.font_family()
    }

    /// Active GPUI monospace font family for code, diffs, and terminals.
    #[must_use]
    pub const fn mono_font_family(&self) -> &'static str {
        self.mono_font.font_family()
    }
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
const fn with_alpha_scaled(packed: u32, scale_pct: u16) -> u32 {
    let (r, g, b) = unpack_rgb(packed);
    let a = (packed & 0xFF) as u16;
    let next = (a * scale_pct + 50) / 100;
    let clamped = if next > 255 { 255 } else { next as u8 };
    pack_rgba(r, g, b, clamped)
}

#[inline]
const fn with_alpha(packed: u32, alpha: u8) -> u32 {
    let (r, g, b) = unpack_rgb(packed);
    pack_rgba(r, g, b, alpha)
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

/// What is behind a frosted window is unknown, so text is measured over mid grey.
const FROSTED_BACKDROP: u32 = 0x8080_80FF;
/// Contrast that WCAG 2 asks of normal text.
const MIN_TEXT_CONTRAST: f32 = 4.5;

/// Draws `top` over the opaque colour `under`, according to the alpha of `top`.
fn over(top: u32, under: u32) -> u32 {
    let alpha = f32::from((top & 0xFF) as u8) / 255.0;
    blend_rgb(under, top, alpha, 0xFF)
}

/// Relative luminance of WCAG 2.
fn luminance(color: u32) -> f32 {
    let linear = |channel: u8| {
        let c = f32::from(channel) / 255.0;
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = unpack_rgb(color);
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

/// Contrast ratio of WCAG 2 between text `fg` and its background `bg`, both
/// `0xRRGGBBAA`, on a window whose background is the opaque colour `backdrop`.
#[must_use]
pub fn contrast_ratio(fg: u32, bg: u32, backdrop: u32) -> f32 {
    let bg = over(bg, backdrop);
    let (a, b) = (luminance(over(fg, bg)), luminance(bg));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Radii tokens (px) on a smooth, rounded hierarchy:
/// - `13px` for softly rounded inset workspace panes
/// - `8px` for controls, buttons, inputs, active nav pills
/// - `9px` for provider icon tiles
/// - `14px` for settings grouped cards & popovers
/// - `16px` for modal outer frames & mini-composer
/// - `20px` for the main composer
pub mod radius {
    pub const PANE: f32 = 13.0;
    pub const KEYCAP: f32 = 6.0;
    pub const TRIGGER: f32 = 7.0;
    pub const CONTROL: f32 = 8.0;
    pub const ROW: f32 = 8.0;
    pub const TILE: f32 = 9.0;
    pub const CARD: f32 = 14.0;
    pub const POPOVER: f32 = 14.0;
    pub const MODAL: f32 = 16.0;
    pub const MINI_COMPOSER: f32 = 16.0;
    pub const COMPOSER: f32 = 20.0;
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
    // --- Core Surface Hierarchy (neutral near-black tonal scale) ---
    /// Outer window frame, titlebar, left sidebar, Settings left rail (`#0B0B0C` dark).
    pub surface_chrome: u32,
    /// Softly rounded inset center chat, right utility pane, terminal, Settings content (`#101011` dark).
    pub surface_canvas: u32,
    /// Settings grouped cards, popovers/menus, KPI cards (`#181819` dark).
    pub surface_raised: u32,
    /// Main composer surface (`#19191B` dark).
    pub surface_composer: u32,
    /// Hover backgrounds, active tab fill, keycap badges, provider tiles, segmented track (`#1F1F22` dark).
    pub surface_subtle: u32,
    /// Active sidebar/settings nav pill, active segmented control segment (`#26262A` dark).
    pub surface_active_item: u32,
    /// Secondary action buttons at rest (`#222226` dark).
    pub surface_button_secondary: u32,
    /// Secondary action buttons on hover (`#2C2C31` dark).
    pub surface_button_secondary_hover: u32,
    /// Soft recessed search/input fill (`#151517` dark solid, translucent in frosted).
    pub surface_input_subtle: u32,
    /// Subtle row hover tint inside borderless settings cards (`rgba(255,255,255,0.03)` dark).
    pub surface_row_hover: u32,
    /// Dimmed modal backdrop behind overlays.
    pub modal_backdrop: u32,

    // --- Legacy surface aliases kept synchronized with the tonal scale ---
    pub bg_canvas: u32,
    pub bg_surface: u32,
    pub bg_surface_elevated: u32,
    pub bg_user_bubble: u32,
    pub bg_pill: u32,
    pub bg_code: u32,

    // --- Border Hierarchy ---
    /// Ultra-subtle whisper edge (`rgba(255,255,255,0.04)` dark).
    pub border_hairline: u32,
    /// Delicate card/composer/popover/modal outline (`rgba(255,255,255,0.08)` dark).
    pub border_subtle: u32,
    /// Focused input outline (`rgba(255,255,255,0.18)` dark).
    pub border_focus: u32,

    // --- Text Hierarchy ---
    /// Titles, nav labels, primary values (`#ECECEF` dark — never stark `#FFFFFF`).
    pub text_primary: u32,
    /// Subtitles, descriptions, placeholders, metadata triggers (`#A6A6AE` dark).
    pub text_secondary: u32,
    /// Section headers, keyboard shortcuts, timestamps, context counts (`#8C8C94` dark).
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
    /// Muted neutral send button arrow foreground when composer is empty (`#101011` dark).
    pub send_disabled_fg: u32,
}

impl ThemeTokens {
    /// Returns the semantic color palette for `(mode, surface)` using the default preset.
    /// Colors are packed `0xRRGGBBAA`.
    #[must_use]
    pub const fn for_mode(mode: ThemeMode, surface: SurfaceStyle) -> Self {
        Self::for_preset(ThemePreset::Default, mode, surface, 100)
    }

    /// Returns the semantic color palette for `(preset, mode, surface, window_opacity)`.
    #[must_use]
    pub const fn for_preset(
        preset: ThemePreset,
        mode: ThemeMode,
        surface: SurfaceStyle,
        window_opacity: u8,
    ) -> Self {
        let opacity = if window_opacity < 35 {
            35
        } else if window_opacity > 100 {
            100
        } else {
            window_opacity
        };
        let mut t = Self::for_preset_solid(preset, mode);
        match (mode, surface) {
            (ThemeMode::Dark, SurfaceStyle::Frosted) => {
                let s = opacity as u16;
                t.surface_chrome = with_alpha_scaled(with_alpha(t.surface_chrome, 0x94), s);
                t.surface_canvas = with_alpha_scaled(with_alpha(t.surface_canvas, 0xB8), s);
                t.surface_raised = with_alpha_scaled(with_alpha(t.surface_raised, 0xC7), s);
                t.surface_composer = with_alpha_scaled(with_alpha(t.surface_composer, 0xCC), s);
                t.surface_subtle = with_alpha_scaled(with_alpha(t.surface_subtle, 0xA6), s);
                t.surface_active_item =
                    with_alpha_scaled(with_alpha(t.surface_active_item, 0xC2), s);
                t.surface_button_secondary =
                    with_alpha_scaled(with_alpha(t.surface_button_secondary, 0xB8), s);
                t.surface_button_secondary_hover =
                    with_alpha_scaled(with_alpha(t.surface_button_secondary_hover, 0xD1), s);
                t.surface_input_subtle = 0xFFFFFF0F;
                t.surface_row_hover = 0xFFFFFF0A;
                t.modal_backdrop = 0x00000059;
                t.border_hairline = 0xFFFFFF0F;
                t.border_subtle = 0xFFFFFF17;
                t.border_focus = 0xFFFFFF2E;
            }
            (ThemeMode::Light, SurfaceStyle::Frosted) => {
                let s = opacity as u16;
                t.surface_chrome = with_alpha_scaled(with_alpha(t.surface_chrome, 0x99), s);
                t.surface_canvas = with_alpha_scaled(with_alpha(t.surface_canvas, 0xC2), s);
                t.surface_raised = with_alpha_scaled(with_alpha(t.surface_raised, 0xD6), s);
                t.surface_composer = with_alpha_scaled(with_alpha(t.surface_composer, 0xDB), s);
                t.surface_subtle = with_alpha_scaled(with_alpha(t.surface_subtle, 0xB3), s);
                t.surface_active_item =
                    with_alpha_scaled(with_alpha(t.surface_active_item, 0xCC), s);
                t.surface_button_secondary =
                    with_alpha_scaled(with_alpha(t.surface_button_secondary, 0xC2), s);
                t.surface_button_secondary_hover =
                    with_alpha_scaled(with_alpha(t.surface_button_secondary_hover, 0xD6), s);
                t.surface_input_subtle = 0x0000000D;
                t.surface_row_hover = 0x0000000A;
                t.modal_backdrop = 0x00000038;
                t.border_hairline = 0x00000012;
                t.border_subtle = 0x0000001A;
                t.border_focus = 0x00000038;
            }
            (_, SurfaceStyle::Solid) if opacity < 100 => {
                let s = opacity as u16;
                t.surface_chrome = with_alpha_scaled(t.surface_chrome, s);
                t.surface_canvas = with_alpha_scaled(t.surface_canvas, s);
                t.surface_raised = with_alpha_scaled(t.surface_raised, s);
                t.surface_composer = with_alpha_scaled(t.surface_composer, s);
            }
            (_, SurfaceStyle::Solid) => {}
        }
        t.bg_canvas = t.surface_canvas;
        t.bg_surface = t.surface_chrome;
        t.bg_surface_elevated = t.surface_raised;
        t.bg_pill = t.surface_subtle;
        t.bg_code = t.surface_canvas;
        t
    }

    /// Solid base palette for each `(preset, mode)` pair.
    #[must_use]
    pub const fn for_preset_solid(preset: ThemePreset, mode: ThemeMode) -> Self {
        match (preset, mode) {
            (ThemePreset::Default, ThemeMode::Light) => Self {
                surface_chrome: 0xF2F2F0FF,
                surface_canvas: 0xFAFAFAFF,
                surface_raised: 0xFFFFFFFF,
                surface_composer: 0xFFFFFFFF,
                surface_subtle: 0xECECEEFF,
                surface_active_item: 0xE3E3E7FF,
                surface_button_secondary: 0xEBEBEEFF,
                surface_button_secondary_hover: 0xE0E0E5FF,
                surface_input_subtle: 0xEAEAEFFF,
                surface_row_hover: 0x00000008,
                modal_backdrop: 0x00000040,
                bg_canvas: 0xFAFAFAFF,
                bg_surface: 0xF2F2F0FF,
                bg_surface_elevated: 0xFFFFFFFF,
                bg_user_bubble: 0xEFEFF2FF,
                bg_pill: 0xECECEEFF,
                bg_code: 0xF5F5F7FF,
                border_hairline: 0x0000000D,
                border_subtle: 0x00000014,
                border_focus: 0x00000033,
                text_primary: 0x18181BFF,
                text_secondary: 0x52525BFF,
                text_muted: 0x63636CFF,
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
            (ThemePreset::Default, ThemeMode::Dark) => Self {
                surface_chrome: 0x0B0B0CFF,
                surface_canvas: 0x101011FF,
                surface_raised: 0x181819FF,
                surface_composer: 0x19191BFF,
                surface_subtle: 0x1F1F22FF,
                surface_active_item: 0x26262AFF,
                surface_button_secondary: 0x222226FF,
                surface_button_secondary_hover: 0x2C2C31FF,
                surface_input_subtle: 0x151517FF,
                surface_row_hover: 0xFFFFFF08,
                modal_backdrop: 0x0000007A,
                bg_canvas: 0x101011FF,
                bg_surface: 0x0B0B0CFF,
                bg_surface_elevated: 0x181819FF,
                bg_user_bubble: 0x1B1B1EFF,
                bg_pill: 0x1F1F22FF,
                bg_code: 0x101011FF,
                border_hairline: 0xFFFFFF0A,
                border_subtle: 0xFFFFFF14,
                border_focus: 0xFFFFFF2E,
                text_primary: 0xECECEFFF,
                text_secondary: 0xA6A6AEFF,
                text_muted: 0x8C8C94FF,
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
                send_disabled_fg: 0x101011FF,
            },
            (ThemePreset::Catppuccin, ThemeMode::Dark) => Self {
                surface_chrome: 0x11111BFF,
                surface_canvas: 0x1E1E2EFF,
                surface_raised: 0x252538FF,
                surface_composer: 0x28283DFF,
                surface_subtle: 0x313244FF,
                surface_active_item: 0x45475AFF,
                surface_button_secondary: 0x313244FF,
                surface_button_secondary_hover: 0x45475AFF,
                surface_input_subtle: 0x181825FF,
                surface_row_hover: 0xFFFFFF0A,
                modal_backdrop: 0x0000007A,
                bg_canvas: 0x1E1E2EFF,
                bg_surface: 0x11111BFF,
                bg_surface_elevated: 0x252538FF,
                bg_user_bubble: 0x2A2B3EFF,
                bg_pill: 0x313244FF,
                bg_code: 0x1E1E2EFF,
                border_hairline: 0xCDD6F40D,
                border_subtle: 0xCDD6F417,
                border_focus: 0xCBA6F74D,
                text_primary: 0xCDD6F4FF,
                text_secondary: 0xA6ADC8FF,
                text_muted: 0x6C7086FF,
                accent: 0xCBA6F7FF,
                accent_soft: 0xCBA6F729,
                accent_text: 0xDEC4FBFF,
                status_ready_bg: 0xA6E3A124,
                status_ready_text: 0xA6E3A1FF,
                status_warning_bg: 0xF9E2AF24,
                status_danger_bg: 0xF38BA824,
                success: 0xA6E3A1FF,
                warning: 0xF9E2AFFF,
                danger: 0xF38BA8FF,
                terminal_fg: 0xCDD6F4FF,
                send_disabled_bg: 0x45475AFF,
                send_disabled_fg: 0x1E1E2EFF,
            },
            (ThemePreset::Catppuccin, ThemeMode::Light) => Self {
                surface_chrome: 0xDCE0E8FF,
                surface_canvas: 0xEFF1F5FF,
                surface_raised: 0xF7F8FBFF,
                surface_composer: 0xFFFFFFFF,
                surface_subtle: 0xE6E9EFFF,
                surface_active_item: 0xCCD0DAFF,
                surface_button_secondary: 0xE6E9EFFF,
                surface_button_secondary_hover: 0xCCD0DAFF,
                surface_input_subtle: 0xE6E9EFFF,
                surface_row_hover: 0x4C4F690A,
                modal_backdrop: 0x00000040,
                bg_canvas: 0xEFF1F5FF,
                bg_surface: 0xDCE0E8FF,
                bg_surface_elevated: 0xF7F8FBFF,
                bg_user_bubble: 0xE6E9EFFF,
                bg_pill: 0xE6E9EFFF,
                bg_code: 0xEFF1F5FF,
                border_hairline: 0x4C4F6912,
                border_subtle: 0x4C4F691C,
                border_focus: 0x8839EF4D,
                text_primary: 0x4C4F69FF,
                text_secondary: 0x6C6F85FF,
                text_muted: 0x8C8FA1FF,
                accent: 0x8839EFFF,
                accent_soft: 0x8839EF24,
                accent_text: 0x7225D6FF,
                status_ready_bg: 0x40A02B24,
                status_ready_text: 0x40A02BFF,
                status_warning_bg: 0xDF8E1D24,
                status_danger_bg: 0xD20F3924,
                success: 0x40A02BFF,
                warning: 0xDF8E1DFF,
                danger: 0xD20F39FF,
                terminal_fg: 0x4C4F69FF,
                send_disabled_bg: 0xBCC0CCFF,
                send_disabled_fg: 0xEFF1F5FF,
            },
            (ThemePreset::Everforest, ThemeMode::Dark) => Self {
                surface_chrome: 0x232A2EFF,
                surface_canvas: 0x2D353BFF,
                surface_raised: 0x343F44FF,
                surface_composer: 0x374247FF,
                surface_subtle: 0x3D484DFF,
                surface_active_item: 0x475258FF,
                surface_button_secondary: 0x3D484DFF,
                surface_button_secondary_hover: 0x475258FF,
                surface_input_subtle: 0x272E33FF,
                surface_row_hover: 0xD3C6AA0A,
                modal_backdrop: 0x0000007A,
                bg_canvas: 0x2D353BFF,
                bg_surface: 0x232A2EFF,
                bg_surface_elevated: 0x343F44FF,
                bg_user_bubble: 0x3A454BFF,
                bg_pill: 0x3D484DFF,
                bg_code: 0x2D353BFF,
                border_hairline: 0xD3C6AA0D,
                border_subtle: 0xD3C6AA1A,
                border_focus: 0xA7C0804D,
                text_primary: 0xD3C6AAFF,
                text_secondary: 0x9DA9A0FF,
                text_muted: 0x7A8478FF,
                accent: 0xA7C080FF,
                accent_soft: 0xA7C08029,
                accent_text: 0xC2D6A3FF,
                status_ready_bg: 0xA7C08024,
                status_ready_text: 0xA7C080FF,
                status_warning_bg: 0xDBBC7F24,
                status_danger_bg: 0xE67E8024,
                success: 0xA7C080FF,
                warning: 0xDBBC7FFF,
                danger: 0xE67E80FF,
                terminal_fg: 0xD3C6AAFF,
                send_disabled_bg: 0x4F585EFF,
                send_disabled_fg: 0x2D353BFF,
            },
            (ThemePreset::Everforest, ThemeMode::Light) => Self {
                surface_chrome: 0xEFEBD4FF,
                surface_canvas: 0xFDF6E3FF,
                surface_raised: 0xFFFBEFFF,
                surface_composer: 0xFFFDF5FF,
                surface_subtle: 0xF4F0D9FF,
                surface_active_item: 0xE6E2CCFF,
                surface_button_secondary: 0xF4F0D9FF,
                surface_button_secondary_hover: 0xE6E2CCFF,
                surface_input_subtle: 0xF4F0D9FF,
                surface_row_hover: 0x5C6A720A,
                modal_backdrop: 0x00000040,
                bg_canvas: 0xFDF6E3FF,
                bg_surface: 0xEFEBD4FF,
                bg_surface_elevated: 0xFFFBEFFF,
                bg_user_bubble: 0xF4F0D9FF,
                bg_pill: 0xF4F0D9FF,
                bg_code: 0xFDF6E3FF,
                border_hairline: 0x5C6A7214,
                border_subtle: 0x5C6A7220,
                border_focus: 0x8DA1014D,
                text_primary: 0x5C6A72FF,
                text_secondary: 0x708089FF,
                text_muted: 0x939F91FF,
                accent: 0x8DA101FF,
                accent_soft: 0x8DA10124,
                accent_text: 0x6F8000FF,
                status_ready_bg: 0x8DA10124,
                status_ready_text: 0x6F8000FF,
                status_warning_bg: 0xDFA00024,
                status_danger_bg: 0xF8555224,
                success: 0x6F8000FF,
                warning: 0xB88200FF,
                danger: 0xD84340FF,
                terminal_fg: 0x5C6A72FF,
                send_disabled_bg: 0xD8D3BAFF,
                send_disabled_fg: 0xFDF6E3FF,
            },
            (ThemePreset::GruvboxMaterial, ThemeMode::Dark) => Self {
                surface_chrome: 0x1D2021FF,
                surface_canvas: 0x282828FF,
                surface_raised: 0x32302FFF,
                surface_composer: 0x363331FF,
                surface_subtle: 0x3C3836FF,
                surface_active_item: 0x504945FF,
                surface_button_secondary: 0x3C3836FF,
                surface_button_secondary_hover: 0x504945FF,
                surface_input_subtle: 0x222222FF,
                surface_row_hover: 0xD4BE980A,
                modal_backdrop: 0x0000007A,
                bg_canvas: 0x282828FF,
                bg_surface: 0x1D2021FF,
                bg_surface_elevated: 0x32302FFF,
                bg_user_bubble: 0x3A3634FF,
                bg_pill: 0x3C3836FF,
                bg_code: 0x282828FF,
                border_hairline: 0xD4BE980D,
                border_subtle: 0xD4BE981A,
                border_focus: 0xE78A4E4D,
                text_primary: 0xD4BE98FF,
                text_secondary: 0xA89984FF,
                text_muted: 0x7C6F64FF,
                accent: 0xE78A4EFF,
                accent_soft: 0xE78A4E29,
                accent_text: 0xF0A878FF,
                status_ready_bg: 0xA9B66524,
                status_ready_text: 0xA9B665FF,
                status_warning_bg: 0xD8A65724,
                status_danger_bg: 0xEA696224,
                success: 0xA9B665FF,
                warning: 0xD8A657FF,
                danger: 0xEA6962FF,
                terminal_fg: 0xD4BE98FF,
                send_disabled_bg: 0x5A524CFF,
                send_disabled_fg: 0x282828FF,
            },
            (ThemePreset::GruvboxMaterial, ThemeMode::Light) => Self {
                surface_chrome: 0xF2E5BCFF,
                surface_canvas: 0xFBF1C7FF,
                surface_raised: 0xFFF9E2FF,
                surface_composer: 0xFFFCF0FF,
                surface_subtle: 0xEBDBB2FF,
                surface_active_item: 0xDFCFA2FF,
                surface_button_secondary: 0xEBDBB2FF,
                surface_button_secondary_hover: 0xDFCFA2FF,
                surface_input_subtle: 0xF2E5BCFF,
                surface_row_hover: 0x6547350A,
                modal_backdrop: 0x00000040,
                bg_canvas: 0xFBF1C7FF,
                bg_surface: 0xF2E5BCFF,
                bg_surface_elevated: 0xFFF9E2FF,
                bg_user_bubble: 0xF2E5BCFF,
                bg_pill: 0xEBDBB2FF,
                bg_code: 0xFBF1C7FF,
                border_hairline: 0x65473514,
                border_subtle: 0x65473522,
                border_focus: 0xC35E0A4D,
                text_primary: 0x654735FF,
                text_secondary: 0x7C6F64FF,
                text_muted: 0x928374FF,
                accent: 0xC35E0AFF,
                accent_soft: 0xC35E0A24,
                accent_text: 0x9E4B06FF,
                status_ready_bg: 0x6C782E24,
                status_ready_text: 0x6C782EFF,
                status_warning_bg: 0xB4710924,
                status_danger_bg: 0xC14A4A24,
                success: 0x6C782EFF,
                warning: 0xB47109FF,
                danger: 0xC14A4AFF,
                terminal_fg: 0x654735FF,
                send_disabled_bg: 0xD5C4A1FF,
                send_disabled_fg: 0xFBF1C7FF,
            },
            (ThemePreset::OnePro, ThemeMode::Dark) => Self {
                surface_chrome: 0x21252BFF,
                surface_canvas: 0x282C34FF,
                surface_raised: 0x2E333DFF,
                surface_composer: 0x313742FF,
                surface_subtle: 0x353B45FF,
                surface_active_item: 0x3E4451FF,
                surface_button_secondary: 0x353B45FF,
                surface_button_secondary_hover: 0x424957FF,
                surface_input_subtle: 0x23272EFF,
                surface_row_hover: 0xABB2BF0A,
                modal_backdrop: 0x0000007A,
                bg_canvas: 0x282C34FF,
                bg_surface: 0x21252BFF,
                bg_surface_elevated: 0x2E333DFF,
                bg_user_bubble: 0x323842FF,
                bg_pill: 0x353B45FF,
                bg_code: 0x282C34FF,
                border_hairline: 0xABB2BF0D,
                border_subtle: 0xABB2BF1A,
                border_focus: 0x61AFEF4D,
                text_primary: 0xABB2BFFF,
                text_secondary: 0x828997FF,
                text_muted: 0x5C6370FF,
                accent: 0x61AFEFFF,
                accent_soft: 0x61AFEF29,
                accent_text: 0x8CC7F7FF,
                status_ready_bg: 0x98C37924,
                status_ready_text: 0x98C379FF,
                status_warning_bg: 0xE5C07B24,
                status_danger_bg: 0xE06C7524,
                success: 0x98C379FF,
                warning: 0xE5C07BFF,
                danger: 0xE06C75FF,
                terminal_fg: 0xABB2BFFF,
                send_disabled_bg: 0x4B5263FF,
                send_disabled_fg: 0x282C34FF,
            },
            (ThemePreset::OnePro, ThemeMode::Light) => Self {
                surface_chrome: 0xEAEAECFF,
                surface_canvas: 0xFAFAFAFF,
                surface_raised: 0xFFFFFFFF,
                surface_composer: 0xFFFFFFFF,
                surface_subtle: 0xE8E8EAFF,
                surface_active_item: 0xDBDBDCFF,
                surface_button_secondary: 0xE8E8EAFF,
                surface_button_secondary_hover: 0xDBDBDCFF,
                surface_input_subtle: 0xEEEEF0FF,
                surface_row_hover: 0x383A420A,
                modal_backdrop: 0x00000040,
                bg_canvas: 0xFAFAFAFF,
                bg_surface: 0xEAEAECFF,
                bg_surface_elevated: 0xFFFFFFFF,
                bg_user_bubble: 0xF0F0F2FF,
                bg_pill: 0xE8E8EAFF,
                bg_code: 0xFAFAFAFF,
                border_hairline: 0x383A4212,
                border_subtle: 0x383A421A,
                border_focus: 0x4078F24D,
                text_primary: 0x383A42FF,
                text_secondary: 0x696C77FF,
                text_muted: 0xA0A1A7FF,
                accent: 0x4078F2FF,
                accent_soft: 0x4078F224,
                accent_text: 0x295ED4FF,
                status_ready_bg: 0x50A14F24,
                status_ready_text: 0x3D8A3CFF,
                status_warning_bg: 0xC1840124,
                status_danger_bg: 0xE4564924,
                success: 0x3D8A3CFF,
                warning: 0xB07800FF,
                danger: 0xD84437FF,
                terminal_fg: 0x383A42FF,
                send_disabled_bg: 0xCACACEFF,
                send_disabled_fg: 0xFAFAFAFF,
            },
            (ThemePreset::TokyoNight, ThemeMode::Dark) => Self {
                surface_chrome: 0x16161EFF,
                surface_canvas: 0x1A1B26FF,
                surface_raised: 0x24283BFF,
                surface_composer: 0x262A3EFF,
                surface_subtle: 0x292E42FF,
                surface_active_item: 0x333952FF,
                surface_button_secondary: 0x292E42FF,
                surface_button_secondary_hover: 0x333952FF,
                surface_input_subtle: 0x16161EFF,
                surface_row_hover: 0xC0CAF50A,
                modal_backdrop: 0x0000007A,
                bg_canvas: 0x1A1B26FF,
                bg_surface: 0x16161EFF,
                bg_surface_elevated: 0x24283BFF,
                bg_user_bubble: 0x282D42FF,
                bg_pill: 0x292E42FF,
                bg_code: 0x1A1B26FF,
                border_hairline: 0xC0CAF50D,
                border_subtle: 0xC0CAF518,
                border_focus: 0x7AA2F74D,
                text_primary: 0xC0CAF5FF,
                text_secondary: 0x9AA5CEFF,
                text_muted: 0x565F89FF,
                accent: 0x7AA2F7FF,
                accent_soft: 0x7AA2F729,
                accent_text: 0xA9C4FAFF,
                status_ready_bg: 0x9ECE6A24,
                status_ready_text: 0x9ECE6AFF,
                status_warning_bg: 0xE0AF6824,
                status_danger_bg: 0xF7768E24,
                success: 0x9ECE6AFF,
                warning: 0xE0AF68FF,
                danger: 0xF7768EFF,
                terminal_fg: 0xC0CAF5FF,
                send_disabled_bg: 0x414868FF,
                send_disabled_fg: 0x1A1B26FF,
            },
            (ThemePreset::TokyoNight, ThemeMode::Light) => Self {
                surface_chrome: 0xD5D6DBFF,
                surface_canvas: 0xE1E2E7FF,
                surface_raised: 0xEBECEFFF,
                surface_composer: 0xF2F3F6FF,
                surface_subtle: 0xCFD1D8FF,
                surface_active_item: 0xC4C6D0FF,
                surface_button_secondary: 0xCFD1D8FF,
                surface_button_secondary_hover: 0xC4C6D0FF,
                surface_input_subtle: 0xD8D9E0FF,
                surface_row_hover: 0x3760BF0A,
                modal_backdrop: 0x00000040,
                bg_canvas: 0xE1E2E7FF,
                bg_surface: 0xD5D6DBFF,
                bg_surface_elevated: 0xEBECEFFF,
                bg_user_bubble: 0xD8D9E0FF,
                bg_pill: 0xCFD1D8FF,
                bg_code: 0xE1E2E7FF,
                border_hairline: 0x3760BF14,
                border_subtle: 0x3760BF20,
                border_focus: 0x2E7DE94D,
                text_primary: 0x3760BFFF,
                text_secondary: 0x6172B0FF,
                text_muted: 0x848CB5FF,
                accent: 0x2E7DE9FF,
                accent_soft: 0x2E7DE924,
                accent_text: 0x1E60BFFF,
                status_ready_bg: 0x58753924,
                status_ready_text: 0x48622DFF,
                status_warning_bg: 0x8C6C3E24,
                status_danger_bg: 0xF52A6524,
                success: 0x48622DFF,
                warning: 0x8C6C3EFF,
                danger: 0xD92055FF,
                terminal_fg: 0x3760BFFF,
                send_disabled_bg: 0xB7B9C4FF,
                send_disabled_fg: 0xE1E2E7FF,
            },
            (ThemePreset::Nord, ThemeMode::Dark) => Self {
                surface_chrome: 0x272C36FF,
                surface_canvas: 0x2E3440FF,
                surface_raised: 0x3B4252FF,
                surface_composer: 0x3E4657FF,
                surface_subtle: 0x434C5EFF,
                surface_active_item: 0x4C566AFF,
                surface_button_secondary: 0x434C5EFF,
                surface_button_secondary_hover: 0x4C566AFF,
                surface_input_subtle: 0x272C36FF,
                surface_row_hover: 0xECEFF40A,
                modal_backdrop: 0x0000007A,
                bg_canvas: 0x2E3440FF,
                bg_surface: 0x272C36FF,
                bg_surface_elevated: 0x3B4252FF,
                bg_user_bubble: 0x3E4657FF,
                bg_pill: 0x434C5EFF,
                bg_code: 0x2E3440FF,
                border_hairline: 0xECEFF40E,
                border_subtle: 0xECEFF41A,
                border_focus: 0x88C0D04D,
                text_primary: 0xECEFF4FF,
                text_secondary: 0xD8DEE9FF,
                text_muted: 0x7B88A1FF,
                accent: 0x88C0D0FF,
                accent_soft: 0x88C0D029,
                accent_text: 0xA3D3E0FF,
                status_ready_bg: 0xA3BE8C24,
                status_ready_text: 0xA3BE8CFF,
                status_warning_bg: 0xEBCB8B24,
                status_danger_bg: 0xBF616A24,
                success: 0xA3BE8CFF,
                warning: 0xEBCB8BFF,
                danger: 0xBF616AFF,
                terminal_fg: 0xECEFF4FF,
                send_disabled_bg: 0x4C566AFF,
                send_disabled_fg: 0x2E3440FF,
            },
            (ThemePreset::Nord, ThemeMode::Light) => Self {
                surface_chrome: 0xE5E9F0FF,
                surface_canvas: 0xECEFF4FF,
                surface_raised: 0xF8F9FBFF,
                surface_composer: 0xFFFFFFFF,
                surface_subtle: 0xD8DEE9FF,
                surface_active_item: 0xCBD3E1FF,
                surface_button_secondary: 0xD8DEE9FF,
                surface_button_secondary_hover: 0xCBD3E1FF,
                surface_input_subtle: 0xE5E9F0FF,
                surface_row_hover: 0x2E34400A,
                modal_backdrop: 0x00000040,
                bg_canvas: 0xECEFF4FF,
                bg_surface: 0xE5E9F0FF,
                bg_surface_elevated: 0xF8F9FBFF,
                bg_user_bubble: 0xE1E6EFFF,
                bg_pill: 0xD8DEE9FF,
                bg_code: 0xECEFF4FF,
                border_hairline: 0x2E344012,
                border_subtle: 0x2E34401C,
                border_focus: 0x5E81AC4D,
                text_primary: 0x2E3440FF,
                text_secondary: 0x4C566AFF,
                text_muted: 0x7B88A1FF,
                accent: 0x5E81ACFF,
                accent_soft: 0x5E81AC24,
                accent_text: 0x45668EFF,
                status_ready_bg: 0x6F905824,
                status_ready_text: 0x587643FF,
                status_warning_bg: 0xB88A2E24,
                status_danger_bg: 0xBF616A24,
                success: 0x587643FF,
                warning: 0x9C721EFF,
                danger: 0xB24B55FF,
                terminal_fg: 0x2E3440FF,
                send_disabled_bg: 0xC2CAD8FF,
                send_disabled_fg: 0xECEFF4FF,
            },
            (ThemePreset::RosePine, ThemeMode::Dark) => Self {
                surface_chrome: 0x14121EFF,
                surface_canvas: 0x191724FF,
                surface_raised: 0x1F1D2EFF,
                surface_composer: 0x232135FF,
                surface_subtle: 0x26233AFF,
                surface_active_item: 0x312E48FF,
                surface_button_secondary: 0x26233AFF,
                surface_button_secondary_hover: 0x312E48FF,
                surface_input_subtle: 0x14121EFF,
                surface_row_hover: 0xE0DEF40A,
                modal_backdrop: 0x0000007A,
                bg_canvas: 0x191724FF,
                bg_surface: 0x14121EFF,
                bg_surface_elevated: 0x1F1D2EFF,
                bg_user_bubble: 0x26233AFF,
                bg_pill: 0x26233AFF,
                bg_code: 0x191724FF,
                border_hairline: 0xE0DEF40D,
                border_subtle: 0xE0DEF418,
                border_focus: 0xC4A7E74D,
                text_primary: 0xE0DEF4FF,
                text_secondary: 0x908CAAFF,
                text_muted: 0x6E6A86FF,
                accent: 0xC4A7E7FF,
                accent_soft: 0xC4A7E729,
                accent_text: 0xD8C4F2FF,
                status_ready_bg: 0x9CCFD824,
                status_ready_text: 0x9CCFD8FF,
                status_warning_bg: 0xF6C17724,
                status_danger_bg: 0xEB6F9224,
                success: 0x9CCFD8FF,
                warning: 0xF6C177FF,
                danger: 0xEB6F92FF,
                terminal_fg: 0xE0DEF4FF,
                send_disabled_bg: 0x403D52FF,
                send_disabled_fg: 0x191724FF,
            },
            (ThemePreset::RosePine, ThemeMode::Light) => Self {
                surface_chrome: 0xF2E9E1FF,
                surface_canvas: 0xFAF4EDFF,
                surface_raised: 0xFFFAF3FF,
                surface_composer: 0xFFFCF7FF,
                surface_subtle: 0xEDE3DAFF,
                surface_active_item: 0xDFDAD9FF,
                surface_button_secondary: 0xEDE3DAFF,
                surface_button_secondary_hover: 0xDFDAD9FF,
                surface_input_subtle: 0xF2E9E1FF,
                surface_row_hover: 0x5752790A,
                modal_backdrop: 0x00000040,
                bg_canvas: 0xFAF4EDFF,
                bg_surface: 0xF2E9E1FF,
                bg_surface_elevated: 0xFFFAF3FF,
                bg_user_bubble: 0xF2E9E1FF,
                bg_pill: 0xEDE3DAFF,
                bg_code: 0xFAF4EDFF,
                border_hairline: 0x57527912,
                border_subtle: 0x5752791C,
                border_focus: 0x907AA94D,
                text_primary: 0x575279FF,
                text_secondary: 0x797593FF,
                text_muted: 0x9893A5FF,
                accent: 0x907AA9FF,
                accent_soft: 0x907AA924,
                accent_text: 0x6F5B88FF,
                status_ready_bg: 0x56949F24,
                status_ready_text: 0x3D7A85FF,
                status_warning_bg: 0xEA9D3424,
                status_danger_bg: 0xB4637A24,
                success: 0x3D7A85FF,
                warning: 0xC47E1CFF,
                danger: 0xB4637AFF,
                terminal_fg: 0x575279FF,
                send_disabled_bg: 0xCECACDFF,
                send_disabled_fg: 0xFAF4EDFF,
            },
            (ThemePreset::Solarized, ThemeMode::Dark) => Self {
                surface_chrome: 0x00212BFF,
                surface_canvas: 0x002B36FF,
                surface_raised: 0x073642FF,
                surface_composer: 0x093B48FF,
                surface_subtle: 0x0B4250FF,
                surface_active_item: 0x125060FF,
                surface_button_secondary: 0x0B4250FF,
                surface_button_secondary_hover: 0x125060FF,
                surface_input_subtle: 0x00212BFF,
                surface_row_hover: 0x93A1A10A,
                modal_backdrop: 0x0000007A,
                bg_canvas: 0x002B36FF,
                bg_surface: 0x00212BFF,
                bg_surface_elevated: 0x073642FF,
                bg_user_bubble: 0x0A3C49FF,
                bg_pill: 0x0B4250FF,
                bg_code: 0x002B36FF,
                border_hairline: 0x93A1A112,
                border_subtle: 0x93A1A120,
                border_focus: 0x268BD24D,
                text_primary: 0x93A1A1FF,
                text_secondary: 0x839496FF,
                text_muted: 0x586E75FF,
                accent: 0x268BD2FF,
                accent_soft: 0x268BD229,
                accent_text: 0x5CB3EFFF,
                status_ready_bg: 0x85990024,
                status_ready_text: 0x99B000FF,
                status_warning_bg: 0xB5890024,
                status_danger_bg: 0xDC322F24,
                success: 0x99B000FF,
                warning: 0xD4A200FF,
                danger: 0xDC322FFF,
                terminal_fg: 0x93A1A1FF,
                send_disabled_bg: 0x184F5DFF,
                send_disabled_fg: 0x002B36FF,
            },
            (ThemePreset::Solarized, ThemeMode::Light) => Self {
                surface_chrome: 0xEEE8D5FF,
                surface_canvas: 0xFDF6E3FF,
                surface_raised: 0xFFFBF0FF,
                surface_composer: 0xFFFDF7FF,
                surface_subtle: 0xE6DFCBFF,
                surface_active_item: 0xDBD3BEFF,
                surface_button_secondary: 0xE6DFCBFF,
                surface_button_secondary_hover: 0xDBD3BEFF,
                surface_input_subtle: 0xEEE8D5FF,
                surface_row_hover: 0x586E750A,
                modal_backdrop: 0x00000040,
                bg_canvas: 0xFDF6E3FF,
                bg_surface: 0xEEE8D5FF,
                bg_surface_elevated: 0xFFFBF0FF,
                bg_user_bubble: 0xF3ECD8FF,
                bg_pill: 0xE6DFCBFF,
                bg_code: 0xFDF6E3FF,
                border_hairline: 0x586E7514,
                border_subtle: 0x586E7522,
                border_focus: 0x268BD24D,
                text_primary: 0x586E75FF,
                text_secondary: 0x657B83FF,
                text_muted: 0x93A1A1FF,
                accent: 0x268BD2FF,
                accent_soft: 0x268BD224,
                accent_text: 0x1A6FA8FF,
                status_ready_bg: 0x85990024,
                status_ready_text: 0x6C7C00FF,
                status_warning_bg: 0xB5890024,
                status_danger_bg: 0xDC322F24,
                success: 0x6C7C00FF,
                warning: 0x9E7600FF,
                danger: 0xCB2926FF,
                terminal_fg: 0x586E75FF,
                send_disabled_bg: 0xD5CEB9FF,
                send_disabled_fg: 0xFDF6E3FF,
            },
        }
    }

    /// `text`, mixed with black (light) or white (dark) in steps of 2 % until it is
    /// readable on every background. The last step is plain black or white.
    fn readable(&self, text: u32, mode: ThemeMode) -> u32 {
        let toward = match mode {
            ThemeMode::Light => 0x0000_00FF,
            ThemeMode::Dark => 0xFFFF_FFFF,
        };
        let backgrounds = [
            self.surface_chrome,
            self.surface_canvas,
            self.surface_raised,
        ];
        (0..=50u8)
            .map(|step| blend_rgb(text, toward, f32::from(step) * 0.02, 0xFF))
            .find(|&color| {
                backgrounds.iter().all(|&background| {
                    contrast_ratio(color, background, FROSTED_BACKDROP) >= MIN_TEXT_CONTRAST
                })
            })
            .unwrap_or(toward)
    }

    /// Returns a palette with an optional `#rrggbb` accent override applied. The text
    /// colour made from it is readable whatever the user chose.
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
            let text = match mode {
                ThemeMode::Dark => blend_rgb(accent, 0xECECEFFF, 0.30, 0xFF),
                ThemeMode::Light => blend_rgb(accent, 0x18181BFF, 0.22, 0xFF),
            };
            self.accent_text = self.readable(text, mode);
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

    /// Quieter tint for purely decorative icons (chevrons, archive/pin/folder glyphs)
    /// so raising `text_muted` for readable small text does not make icons overly bright.
    #[must_use]
    pub const fn icon_muted(self) -> u32 {
        with_alpha(self.text_muted, 0xB8)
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
    fn dark_tokens_use_neutral_near_black_scale() {
        let t = ThemeTokens::for_mode(ThemeMode::Dark, SurfaceStyle::Solid);
        assert_eq!(t.surface_chrome, 0x0B0B0CFF);
        assert_eq!(t.surface_canvas, 0x101011FF);
        assert_eq!(t.surface_raised, 0x181819FF);
        assert_eq!(t.surface_composer, 0x19191BFF);
        assert_eq!(t.surface_subtle, 0x1F1F22FF);
        assert_eq!(t.surface_active_item, 0x26262AFF);
        assert_eq!(t.surface_button_secondary, 0x222226FF);
        assert_eq!(t.surface_button_secondary_hover, 0x2C2C31FF);
        assert_eq!(t.surface_input_subtle, 0x151517FF);
        assert_eq!(t.bg_canvas, 0x101011FF);
        assert_eq!(t.bg_surface, 0x0B0B0CFF);
        assert_eq!(t.bg_surface_elevated, 0x181819FF);
        assert_eq!(t.bg_user_bubble, 0x1B1B1EFF);
        assert_eq!(t.bg_pill, 0x1F1F22FF);
        assert_eq!(t.bg_code, 0x101011FF);
        assert_eq!(t.border_hairline, 0xFFFFFF0A);
        assert_eq!(t.border_subtle, 0xFFFFFF14);
        assert_eq!(t.border_focus, 0xFFFFFF2E);
        assert_eq!(t.text_primary, 0xECECEFFF);
        assert_eq!(t.text_secondary, 0xA6A6AEFF);
        assert_eq!(t.text_muted, 0x8C8C94FF);
        assert_eq!(t.accent, 0x9482F0FF);
        assert_eq!(t.accent_soft, 0x9482F029);
        assert_eq!(t.accent_text, 0xB4A7F7FF);
        assert_eq!(t.status_ready_bg, 0x34D3991F);
        assert_eq!(t.status_ready_text, 0x5ED0A5FF);
        assert_eq!(t.send_disabled_fg, 0x101011FF);
        assert_eq!(t.popover_bg(), 0x181819FF);
        assert_eq!(t.icon_muted(), 0x8C8C94B8);
        assert_eq!(
            ThemePreset::Default.preview_swatches(ThemeMode::Dark),
            [0x0B0B0CFF, 0x101011FF, 0x9482F0FF]
        );
    }

    #[test]
    fn frosted_dark_tokens_use_translucent_alpha_surfaces() {
        let f = ThemeTokens::for_mode(ThemeMode::Dark, SurfaceStyle::Frosted);
        assert_eq!(f.surface_chrome & 0xFF, 0x94);
        assert_eq!(f.surface_canvas & 0xFF, 0xB8);
        assert_eq!(f.surface_raised & 0xFF, 0xC7);
        assert_eq!(f.modal_backdrop & 0xFF, 0x59);
    }
}
