//! Zeal Light/Dark and Solid/Frosted surface color tokens.

use gpui::{Rgba, WindowBackgroundAppearance, rgba};

/// Color polarity selected by the user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ThemeMode {
    Light,
    #[default]
    Dark,
}

/// Window surface style controlling opaque vs. compositor-blurred glass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SurfaceStyle {
    #[default]
    Solid,
    Frosted,
}

/// Semantic RGBA palette for the Zeal GPUI frontend.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemeTokens {
    pub bg_canvas: u32,
    pub bg_surface: u32,
    pub bg_surface_elevated: u32,
    pub bg_user_bubble: u32,
    pub bg_pill: u32,
    pub bg_code: u32,
    pub border_hairline: u32,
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
                bg_canvas: 0xF7F7F5FF,
                bg_surface: 0xFFFFFFFF,
                bg_surface_elevated: 0xF0F0ECFF,
                bg_user_bubble: 0xE7EFEAFF,
                bg_pill: 0xECECE8FF,
                bg_code: 0xF1F3F5FF,
                border_hairline: 0xDCDDDAFF,
                text_primary: 0x1A1B1EFF,
                text_secondary: 0x4A4E57FF,
                text_muted: 0x7A808AFF,
                accent: 0x1F6F5CFF,
                accent_soft: 0xDCECE7FF,
                success: 0x1E7E4EFF,
                warning: 0xB4690EFF,
                danger: 0xC0392BFF,
            },
            (ThemeMode::Light, SurfaceStyle::Frosted) => Self {
                bg_canvas: 0xF4F5F3C8,
                bg_surface: 0xFFFFFFCC,
                bg_surface_elevated: 0xF2F3F0D6,
                bg_user_bubble: 0xDCEBE4DC,
                bg_pill: 0xE9EAE6CC,
                bg_code: 0xEFF2F5D9,
                border_hairline: 0xC8CCC699,
                text_primary: 0x18191CFF,
                text_secondary: 0x444852FF,
                text_muted: 0x6F7580FF,
                accent: 0x1A6B57FF,
                accent_soft: 0xD3E8E1CC,
                success: 0x1B7849FF,
                warning: 0xAA620CFF,
                danger: 0xB93426FF,
            },
            (ThemeMode::Dark, SurfaceStyle::Solid) => Self {
                bg_canvas: 0x111214FF,
                bg_surface: 0x181A1EFF,
                bg_surface_elevated: 0x202329FF,
                bg_user_bubble: 0x1E2F2BFF,
                bg_pill: 0x242830FF,
                bg_code: 0x0C0E11FF,
                border_hairline: 0x2A2E37FF,
                text_primary: 0xECEEF2FF,
                text_secondary: 0xA8B0BDFF,
                text_muted: 0x6F7785FF,
                accent: 0x4CC09DFF,
                accent_soft: 0x1B352EFF,
                success: 0x52C480FF,
                warning: 0xE0A243FF,
                danger: 0xE86A60FF,
            },
            (ThemeMode::Dark, SurfaceStyle::Frosted) => Self {
                bg_canvas: 0x121418C4,
                bg_surface: 0x1A1D23CC,
                bg_surface_elevated: 0x232730D6,
                bg_user_bubble: 0x1D332ED8,
                bg_pill: 0x272C36C8,
                bg_code: 0x0D1014D6,
                border_hairline: 0xFFFFFF22,
                text_primary: 0xF1F3F7FF,
                text_secondary: 0xB4BCC9FF,
                text_muted: 0x7D8696FF,
                accent: 0x5AD0ACFF,
                accent_soft: 0x1D3E36C8,
                success: 0x5CD08AFF,
                warning: 0xEBB053FF,
                danger: 0xF0776EFF,
            },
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

    /// Converts a packed `0xRRGGBBAA` token into a GPUI [`Rgba`] color.
    #[must_use]
    pub fn color(packed: u32) -> Rgba {
        rgba(packed)
    }
}
