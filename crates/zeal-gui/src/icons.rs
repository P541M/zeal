//! Embedded Lucide SVG icon asset source and GPUI element helpers.

use crate::models::ProviderBrand;
use crate::theme::{ThemeMode, ThemeTokens};
use gpui::{AssetSource, Result, Rgba, SharedString, Styled, Svg, px, svg};
use std::borrow::Cow;

pub use lucide_static_svg::Icon;

/// Crisp embedded minimalist vector logos for connected LLM & CLI providers.
const PROVIDER_ANTHROPIC_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><path d="M14.2 5h2.5L21 19h-2.55l-4.25-14zM7.3 5h2.7l4.25 14h-2.5l-.88-3.15H6.43L5.55 19H3L7.3 5zm-.2 8.75h3.1L8.65 8.25 7.1 13.75z"/></svg>"#;

const PROVIDER_GEMINI_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><path d="M12 2.5C12.85 8.15 15.85 11.15 21.5 12C15.85 12.85 12.85 15.85 12 21.5C11.15 15.85 8.15 12.85 2.5 12C8.15 11.15 11.15 8.15 12 2.5Z"/></svg>"#;

const PROVIDER_OPENAI_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="8.5"/><polygon points="12 7.2 16.15 9.6 16.15 14.4 12 16.8 7.85 14.4 7.85 9.6"/><line x1="12" y1="3.5" x2="12" y2="7.2"/><line x1="19.35" y1="7.75" x2="16.15" y2="9.6"/><line x1="19.35" y1="16.25" x2="16.15" y2="14.4"/><line x1="12" y1="20.5" x2="12" y2="16.8"/><line x1="4.65" y1="16.25" x2="7.85" y2="14.4"/><line x1="4.65" y1="7.75" x2="7.85" y2="9.6"/></svg>"#;

const PROVIDER_CLAUDE_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round"><line x1="12" y1="3.5" x2="12" y2="20.5"/><line x1="3.5" y1="12" x2="20.5" y2="12"/><line x1="6" y1="6" x2="18" y2="18"/><line x1="18" y1="6" x2="6" y2="18"/></svg>"#;

const PROVIDER_CODEX_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><polygon points="12 3 19.8 7.5 19.8 16.5 12 21 4.2 16.5 4.2 7.5"/><polyline points="9.2 9.8 11.8 12 9.2 14.2"/><line x1="13" y1="14.2" x2="15.5" y2="14.2"/></svg>"#;

const PROVIDER_ACP_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="5.5" r="2.3"/><circle cx="5.8" cy="17.2" r="2.3"/><circle cx="18.2" cy="17.2" r="2.3"/><line x1="10.8" y1="7.6" x2="7" y2="15.1"/><line x1="13.2" y1="7.6" x2="17" y2="15.1"/><line x1="8.1" y1="17.2" x2="15.9" y2="17.2"/></svg>"#;

const BRAND_MARK_PATH: &str = "brand/zeal-mark.svg";
const BRAND_MARK_SVG: &[u8] = include_bytes!("../../../assets/brand/zeal-mark.svg");

/// Renders the Zeal mark at `size_px`, tinted with a packed `0xRRGGBBAA` color token.
#[must_use]
pub fn brand_mark(size_px: f32, color: u32) -> Svg {
    svg()
        .path(BRAND_MARK_PATH)
        .size(px(size_px))
        .flex_shrink_0()
        .text_color(ThemeTokens::color(color))
}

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
        if path == BRAND_MARK_PATH {
            return Ok(Some(Cow::Borrowed(BRAND_MARK_SVG)));
        }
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
            Icon::ArrowUp,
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
