//! Embedded Lucide SVG icon asset source and GPUI element helpers.

use crate::models::ProviderBrand;
use crate::theme::{ThemeMode, ThemeTokens};
use gpui::{AssetSource, Result, Rgba, SharedString, Styled, Svg, px, svg};
use std::borrow::Cow;

pub use lucide_static_svg::Icon;

/// Crisp embedded monochrome vector logos for connected LLM & CLI providers.
const PROVIDER_ANTHROPIC_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><path d="M13.65 4h2.85l5.5 16h-2.9l-5.45-16zm-6.15 0h2.85l5.5 16h-2.9l-1.15-3.55H6.1L4.95 20H2.05L7.5 4zm-.55 9.85h3.95L8.92 7.8 6.95 13.85z"/></svg>"#;

const PROVIDER_GEMINI_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><path d="M12 2.5C12.95 7.85 16.15 11.05 21.5 12c-5.35.95-8.55 4.15-9.5 9.5-.95-5.35-4.15-8.55-9.5-9.5 5.35-.95 8.55-4.15 9.5-9.5z"/></svg>"#;

const PROVIDER_OPENAI_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M12 2.75a4.6 4.6 0 0 1 4.35 3.1 4.6 4.6 0 0 1 3.8 6.2 4.6 4.6 0 0 1-2.25 6.4 4.6 4.6 0 0 1-5.9 2.8 4.6 4.6 0 0 1-5.9-2.8 4.6 4.6 0 0 1-2.25-6.4 4.6 4.6 0 0 1 3.8-6.2A4.6 4.6 0 0 1 12 2.75z"/><polygon points="12 8.4 15.1 10.2 15.1 13.8 12 15.6 8.9 13.8 8.9 10.2"/></svg>"#;

const PROVIDER_CLAUDE_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round"><line x1="12" y1="2.5" x2="12" y2="21.5"/><line x1="2.5" y1="12" x2="21.5" y2="12"/><line x1="5.3" y1="5.3" x2="18.7" y2="18.7"/><line x1="18.7" y1="5.3" x2="5.3" y2="18.7"/></svg>"#;

const PROVIDER_CODEX_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><polygon points="12 2.5 20.2 7.25 20.2 16.75 12 21.5 3.8 16.75 3.8 7.25"/><polyline points="9 9.5 11.8 12 9 14.5"/><line x1="13" y1="14.5" x2="15.8" y2="14.5"/></svg>"#;

const PROVIDER_ACP_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="5.5" r="2.5"/><circle cx="5.5" cy="17.5" r="2.5"/><circle cx="18.5" cy="17.5" r="2.5"/><line x1="10.7" y1="7.7" x2="6.8" y2="15.3"/><line x1="13.3" y1="7.7" x2="17.2" y2="15.3"/><line x1="8" y1="17.5" x2="16" y2="17.5"/></svg>"#;

fn provider_asset_bytes(path: &str) -> Option<&'static [u8]> {
    match path {
        "providers/anthropic.svg" => Some(PROVIDER_ANTHROPIC_SVG),
        "providers/gemini.svg" => Some(PROVIDER_GEMINI_SVG),
        "providers/openai.svg" => Some(PROVIDER_OPENAI_SVG),
        "providers/claude.svg" => Some(PROVIDER_CLAUDE_SVG),
        "providers/codex.svg" => Some(PROVIDER_CODEX_SVG),
        "providers/acp.svg" => Some(PROVIDER_ACP_SVG),
        _ => None,
    }
}

/// GPUI [`AssetSource`] serving embedded official Lucide SVGs and provider brand logos.
pub struct LucideAssets;

impl AssetSource for LucideAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = provider_asset_bytes(path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        Ok(lucide_static_svg::asset_bytes(path).map(Cow::Borrowed))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let prefix = path.trim_start_matches('/');
        let mut items: Vec<SharedString> = Icon::all()
            .iter()
            .map(|icon| icon.asset_path())
            .filter(|asset| asset.starts_with(prefix))
            .map(SharedString::from)
            .collect();
        for brand in ProviderBrand::ORDER {
            let asset = brand.logo_asset_path();
            if asset.starts_with(prefix) {
                items.push(SharedString::from(asset));
            }
        }
        Ok(items)
    }
}

/// Renders an embedded provider logo SVG at `size_px` using a packed `0xRRGGBBAA` color token.
#[must_use]
pub fn provider_logo(brand: ProviderBrand, size_px: f32, color: u32) -> Svg {
    svg()
        .path(brand.logo_asset_path())
        .size(px(size_px))
        .flex_shrink_0()
        .text_color(ThemeTokens::color(color))
}

/// Returns a refined, theme-tuned packed `0xRRGGBBAA` brand accent for `brand`.
#[must_use]
pub const fn provider_brand_color(brand: ProviderBrand, mode: ThemeMode) -> u32 {
    match (brand, mode) {
        (ProviderBrand::Anthropic | ProviderBrand::ClaudeCode, ThemeMode::Dark) => 0xE6A074FF,
        (ProviderBrand::Anthropic | ProviderBrand::ClaudeCode, ThemeMode::Light) => 0xC4652EFF,
        (ProviderBrand::Gemini, ThemeMode::Dark) => 0x7EB6FFFF,
        (ProviderBrand::Gemini, ThemeMode::Light) => 0x2B6CE0FF,
        (ProviderBrand::OpenAi | ProviderBrand::Codex, ThemeMode::Dark) => 0x6FD6A8FF,
        (ProviderBrand::OpenAi | ProviderBrand::Codex, ThemeMode::Light) => 0x168058FF,
        (ProviderBrand::Acp, ThemeMode::Dark) => 0xB8A6FFFF,
        (ProviderBrand::Acp, ThemeMode::Light) => 0x6247CCFF,
    }
}

/// Renders an official Lucide SVG icon at `size_px` using a packed `0xRRGGBBAA` color token.
#[must_use]
pub fn lucide_icon(icon: Icon, size_px: f32, color: u32) -> Svg {
    lucide_icon_rgba(icon, size_px, ThemeTokens::color(color))
}

/// Renders an official Lucide SVG icon at `size_px` using an explicit [`Rgba`] color.
#[must_use]
pub fn lucide_icon_rgba(icon: Icon, size_px: f32, color: Rgba) -> Svg {
    svg()
        .path(icon.asset_path())
        .size(px(size_px))
        .flex_shrink_0()
        .text_color(color)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_all_zeal_ui_icons() {
        let assets = LucideAssets;
        let used = [
            Icon::PanelLeft,
            Icon::PanelRight,
            Icon::ArrowLeft,
            Icon::ArrowRight,
            Icon::Plus,
            Icon::Minus,
            Icon::Search,
            Icon::Square,
            Icon::Copy,
            Icon::X,
            Icon::Settings,
            Icon::GitBranch,
            Icon::ChevronDown,
            Icon::ChevronRight,
            Icon::Folder,
            Icon::FolderOpen,
            Icon::FolderPlus,
            Icon::File,
            Icon::Lock,
            Icon::Shield,
            Icon::ShieldExclamationPoint,
            Icon::TriangleExclamationPoint,
            Icon::ChevronDown,
            Icon::Check,
            Icon::Ellipsis,
            Icon::Pencil,
            Icon::Pin,
            Icon::PinOff,
            Icon::Archive,
            Icon::ArchiveArrowUp,
            Icon::Send,
            Icon::Image,
            Icon::FileText,
            Icon::FileDiff,
            Icon::SquareTerminal,
            Icon::MessageSquarePlus,
            Icon::Clock,
            Icon::Activity,
            Icon::SlidersHorizontal,
            Icon::Palette,
            Icon::Bell,
            Icon::KeyRound,
            Icon::Bot,
            Icon::Sparkles,
            Icon::Puzzle,
            Icon::Plug,
            Icon::ShieldCheck,
            Icon::Webhook,
            Icon::Brain,
            Icon::Globe,
            Icon::ChartColumn,
            Icon::Keyboard,
            Icon::HardDrive,
            Icon::RotateCcw,
            Icon::Trash,
        ];
        for icon in used {
            let loaded = assets
                .load(icon.asset_path())
                .expect("asset load should not fail");
            assert!(
                loaded.is_some(),
                "expected SVG bytes for {}",
                icon.asset_path()
            );
        }
        assert!(
            assets
                .load("icons/does-not-exist.svg")
                .expect("unknown path should return Ok(None)")
                .is_none()
        );
    }

    #[test]
    fn loads_all_provider_brand_logos() {
        use crate::models::ProviderBrand;
        use crate::theme::ThemeMode;

        let assets = LucideAssets;
        for brand in ProviderBrand::ORDER {
            let bytes = assets
                .load(brand.logo_asset_path())
                .expect("asset load should not fail")
                .unwrap_or_else(|| panic!("missing SVG for {}", brand.logo_asset_path()));
            let text = std::str::from_utf8(&bytes).expect("valid utf-8 svg");
            assert!(
                text.contains("<svg"),
                "not svg: {}",
                brand.logo_asset_path()
            );
            assert!(
                text.contains("viewBox"),
                "missing viewBox: {}",
                brand.logo_asset_path()
            );
            assert_ne!(provider_brand_color(brand, ThemeMode::Dark), 0);
            assert_ne!(provider_brand_color(brand, ThemeMode::Light), 0);
        }
    }
}
