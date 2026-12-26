//! Embedded Lucide SVG icon asset source and GPUI element helpers.

use crate::theme::ThemeTokens;
use gpui::{AssetSource, Result, Rgba, SharedString, Styled, Svg, px, svg};
use std::borrow::Cow;

pub use lucide_static_svg::Icon;

/// GPUI [`AssetSource`] serving embedded official Lucide SVG icons.
pub struct LucideAssets;

impl AssetSource for LucideAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(lucide_static_svg::asset_bytes(path).map(Cow::Borrowed))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let prefix = path.trim_start_matches('/');
        let items = Icon::all()
            .iter()
            .map(|icon| icon.asset_path())
            .filter(|asset| asset.starts_with(prefix))
            .map(SharedString::from)
            .collect();
        Ok(items)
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
}
