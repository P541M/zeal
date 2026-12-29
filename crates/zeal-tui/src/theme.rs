//! Terminal color palette and monochrome theme support for `zeal-tui`.
//!
//! Respects `NO_COLOR` (per <https://no-color.org/>: any nonempty value disables
//! ANSI colors; unset or empty preserves color) and `TERM=dumb`.
//!
//! In color mode, every foreground style either inherits the terminal's default
//! foreground (`Color::Reset`) with text modifiers (`BOLD`, `DIM`, `ITALIC`,
//! `UNDERLINED`, `REVERSED`) or uses standard ANSI 16 chromatic accents (`Red`,
//! `Green`, `Yellow`, `Blue`, `Magenta`, `Cyan`). Unpaired `Color::White`,
//! `Color::Black`, `Color::Gray`, `Color::DarkGray`, and `Color::Light*` on the
//! default terminal background are avoided so text stays readable across both
//! light and dark terminal palettes.
//!
//! In monochrome mode, no explicit foreground or background colors are emitted;
//! hierarchy, focus, and selection rely on modifiers (`REVERSED`, `BOLD`,
//! `UNDERLINED`, `DIM`, `ITALIC`) paired with explicit text and symbol markers.

use ratatui::style::{Color, Modifier, Style};
use std::ffi::OsStr;

/// Active terminal color capability mode for `zeal-tui`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorMode {
    /// Standard ANSI palette safe across light and dark terminal themes.
    #[default]
    Color,
    /// Monochrome mode (`NO_COLOR` nonempty or `TERM=dumb`): no explicit ANSI
    /// foreground or background colors are emitted.
    Monochrome,
}

impl ColorMode {
    /// Detects the active [`ColorMode`] from the current process environment.
    #[must_use]
    pub fn detect() -> Self {
        if std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) {
            return Self::Monochrome;
        }
        let term = std::env::var_os("TERM");
        Self::from_env(None, term.as_deref().and_then(OsStr::to_str))
    }

    /// Pure environment-based detection for deterministic testing.
    ///
    /// Per <https://no-color.org/>, any nonempty `NO_COLOR` value disables
    /// color, while an unset or empty `NO_COLOR=""` preserves color.
    /// `TERM=dumb` also selects monochrome mode.
    #[must_use]
    pub fn from_env(no_color: Option<&str>, term: Option<&str>) -> Self {
        if no_color.is_some_and(|v| !v.is_empty()) {
            return Self::Monochrome;
        }
        if term.is_some_and(|v| v.eq_ignore_ascii_case("dumb")) {
            return Self::Monochrome;
        }
        Self::Color
    }

    /// Returns `true` when explicit ANSI colors are disabled.
    #[must_use]
    pub const fn is_monochrome(self) -> bool {
        matches!(self, Self::Monochrome)
    }
}

/// User-selectable color presets for `zeal-tui`.
///
/// When [`ColorMode::Monochrome`] is active (nonempty `NO_COLOR` or
/// `TERM=dumb`), every preset emits zero explicit ANSI colors and preserves
/// emphasis modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemePreset {
    #[default]
    Default,
    Ocean,
    Forest,
    Amber,
    HighContrast,
    Monochrome,
}

impl ThemePreset {
    /// All supported TUI theme presets in cycle order.
    pub const ALL: [Self; 6] = [
        Self::Default,
        Self::Ocean,
        Self::Forest,
        Self::Amber,
        Self::HighContrast,
        Self::Monochrome,
    ];

    /// Parses a preset name from `[tui] theme`, falling back to [`Self::Default`].
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        match name {
            "ocean" => Self::Ocean,
            "forest" => Self::Forest,
            "amber" => Self::Amber,
            "high_contrast" => Self::HighContrast,
            "monochrome" => Self::Monochrome,
            _ => Self::Default,
        }
    }

    /// Config identifier for this preset.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Ocean => "ocean",
            Self::Forest => "forest",
            Self::Amber => "amber",
            Self::HighContrast => "high_contrast",
            Self::Monochrome => "monochrome",
        }
    }

    /// Human-readable label for help and settings views.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Ocean => "Ocean",
            Self::Forest => "Forest",
            Self::Amber => "Amber",
            Self::HighContrast => "High Contrast",
            Self::Monochrome => "Monochrome",
        }
    }

    /// Next preset in [`Self::ALL`] cycle order.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Default => Self::Ocean,
            Self::Ocean => Self::Forest,
            Self::Forest => Self::Amber,
            Self::Amber => Self::HighContrast,
            Self::HighContrast => Self::Monochrome,
            Self::Monochrome => Self::Default,
        }
    }
}

/// Semantic style palette for all `zeal-tui` surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Theme {
    mode: ColorMode,
    preset: ThemePreset,
}

impl Theme {
    /// Creates a [`Theme`] by inspecting `NO_COLOR` and `TERM`.
    #[must_use]
    pub fn detect() -> Self {
        Self {
            mode: ColorMode::detect(),
            preset: ThemePreset::Default,
        }
    }

    /// Creates a [`Theme`] for the given [`ColorMode`].
    #[must_use]
    pub const fn new(mode: ColorMode) -> Self {
        Self {
            mode,
            preset: ThemePreset::Default,
        }
    }

    /// Returns a copy of this [`Theme`] with the given [`ThemePreset`], preserving [`ColorMode`].
    #[must_use]
    pub const fn with_preset(self, preset: ThemePreset) -> Self {
        Self {
            mode: self.mode,
            preset,
        }
    }

    /// Creates a [`Theme`] with ANSI colors enabled.
    #[must_use]
    pub const fn color() -> Self {
        Self::new(ColorMode::Color)
    }

    /// Creates a monochrome [`Theme`] with no explicit ANSI colors.
    #[must_use]
    pub const fn monochrome() -> Self {
        Self::new(ColorMode::Monochrome)
    }

    /// Returns the active [`ColorMode`].
    #[must_use]
    pub const fn mode(self) -> ColorMode {
        self.mode
    }

    /// Returns the configured [`ThemePreset`].
    #[must_use]
    pub const fn preset(self) -> ThemePreset {
        self.preset
    }

    /// Returns `true` when explicit ANSI colors are disabled by environment or preset.
    #[must_use]
    pub const fn is_monochrome(self) -> bool {
        self.mode.is_monochrome() || matches!(self.preset, ThemePreset::Monochrome)
    }

    /// Default body text inheriting the terminal's foreground and background.
    #[must_use]
    pub const fn text(self) -> Style {
        Style::new()
    }

    /// Emphasized default text.
    #[must_use]
    pub const fn bold(self) -> Style {
        Style::new().add_modifier(Modifier::BOLD)
    }

    /// Readable secondary detail text (approval details, diff context, code
    /// body, field labels). Uses the terminal's default foreground so it never
    /// disappears on light palettes.
    #[must_use]
    pub const fn detail(self) -> Style {
        Style::new()
    }

    /// De-emphasized chrome, hints, and thinking text. Uses `DIM` on the
    /// terminal's default foreground instead of fixed gray/dark-gray values.
    /// `HighContrast` uses `ITALIC` so dimmed text stays legible.
    #[must_use]
    pub const fn muted(self) -> Style {
        if !self.is_monochrome() && matches!(self.preset, ThemePreset::HighContrast) {
            Style::new().add_modifier(Modifier::ITALIC)
        } else {
            Style::new().add_modifier(Modifier::DIM)
        }
    }

    /// Top status bar style.
    #[must_use]
    pub const fn status_bar(self) -> Style {
        if self.is_monochrome() {
            return Style::new()
                .add_modifier(Modifier::REVERSED)
                .add_modifier(Modifier::BOLD);
        }
        match self.preset {
            ThemePreset::Default | ThemePreset::Monochrome => Style::new()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
            ThemePreset::Ocean => Style::new()
                .fg(Color::Black)
                .bg(Color::Blue)
                .add_modifier(Modifier::BOLD),
            ThemePreset::Forest => Style::new()
                .fg(Color::Black)
                .bg(Color::Green)
                .add_modifier(Modifier::BOLD),
            ThemePreset::Amber => Style::new()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
            ThemePreset::HighContrast => Style::new()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED),
        }
    }

    /// Highlighted list item or active tab.
    #[must_use]
    pub const fn selected(self) -> Style {
        if self.is_monochrome() {
            return Style::new()
                .add_modifier(Modifier::REVERSED)
                .add_modifier(Modifier::BOLD);
        }
        match self.preset {
            ThemePreset::Default | ThemePreset::Ocean | ThemePreset::Monochrome => Style::new()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
            ThemePreset::Forest => Style::new()
                .fg(Color::Black)
                .bg(Color::Green)
                .add_modifier(Modifier::BOLD),
            ThemePreset::Amber => Style::new()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
            ThemePreset::HighContrast => Style::new()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED),
        }
    }

    /// Highlighted list item awaiting destructive confirmation (e.g. rewind).
    #[must_use]
    pub const fn selected_warning(self) -> Style {
        if self.is_monochrome() {
            return Style::new()
                .add_modifier(Modifier::REVERSED)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED);
        }
        match self.preset {
            ThemePreset::Amber | ThemePreset::HighContrast => Style::new()
                .fg(Color::White)
                .bg(Color::Red)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED),
            _ => Style::new()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        }
    }

    /// Inactive tab label.
    #[must_use]
    pub const fn inactive_tab(self) -> Style {
        self.muted()
    }

    /// Focused panel or modal border.
    #[must_use]
    pub const fn border_focus(self) -> Style {
        if self.is_monochrome() {
            return Style::new().add_modifier(Modifier::BOLD);
        }
        match self.preset {
            ThemePreset::Default | ThemePreset::Monochrome => Style::new().fg(Color::Cyan),
            ThemePreset::Ocean => Style::new().fg(Color::Blue),
            ThemePreset::Forest => Style::new().fg(Color::Green),
            ThemePreset::Amber => Style::new().fg(Color::Yellow),
            ThemePreset::HighContrast => Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        }
    }

    /// Warning, permission-approval, or workspace-trust border.
    #[must_use]
    pub const fn border_warning(self) -> Style {
        if self.is_monochrome() {
            return Style::new().add_modifier(Modifier::BOLD);
        }
        match self.preset {
            ThemePreset::Amber => Style::new().fg(Color::Red),
            ThemePreset::HighContrast => {
                Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD)
            }
            _ => Style::new().fg(Color::Yellow),
        }
    }

    /// Side-chat panel border.
    #[must_use]
    pub const fn border_side(self) -> Style {
        if self.is_monochrome() {
            return Style::new().add_modifier(Modifier::BOLD);
        }
        match self.preset {
            ThemePreset::Ocean | ThemePreset::Forest => Style::new().fg(Color::Cyan),
            ThemePreset::HighContrast => {
                Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD)
            }
            _ => Style::new().fg(Color::Magenta),
        }
    }

    /// Positive status (completed tool, added diff line, active skill, set key).
    #[must_use]
    pub const fn success(self) -> Style {
        if self.is_monochrome() {
            return Style::new();
        }
        match self.preset {
            ThemePreset::HighContrast => Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
            _ => Style::new().fg(Color::Green),
        }
    }

    /// Emphasized positive label (`You:`, `Q:`, approval hotkeys).
    #[must_use]
    pub const fn success_bold(self) -> Style {
        if self.is_monochrome() {
            return Style::new().add_modifier(Modifier::BOLD);
        }
        match self.preset {
            ThemePreset::HighContrast => Style::new()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED),
            _ => Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
        }
    }

    /// Error or failure status (failed tool, removed diff line, invalid skill).
    #[must_use]
    pub const fn error(self) -> Style {
        if self.is_monochrome() {
            return Style::new().add_modifier(Modifier::BOLD);
        }
        match self.preset {
            ThemePreset::HighContrast => Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
            _ => Style::new().fg(Color::Red),
        }
    }

    /// Critical review finding.
    #[must_use]
    pub const fn error_italic(self) -> Style {
        if self.is_monochrome() {
            return Style::new()
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::ITALIC);
        }
        match self.preset {
            ThemePreset::HighContrast => Style::new()
                .fg(Color::Red)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::ITALIC),
            _ => Style::new().fg(Color::Red).add_modifier(Modifier::ITALIC),
        }
    }

    /// Warning, pending, or attention status.
    #[must_use]
    pub const fn warning(self) -> Style {
        if self.is_monochrome() {
            return Style::new().add_modifier(Modifier::UNDERLINED);
        }
        match self.preset {
            ThemePreset::HighContrast => {
                Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD)
            }
            _ => Style::new().fg(Color::Yellow),
        }
    }

    /// Emphasized warning or approval label (`System:`, pending tool name).
    #[must_use]
    pub const fn warning_bold(self) -> Style {
        if self.is_monochrome() {
            return Style::new()
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED);
        }
        match self.preset {
            ThemePreset::HighContrast => Style::new()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED),
            _ => Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        }
    }

    /// Warning review finding.
    #[must_use]
    pub const fn warning_italic(self) -> Style {
        if self.is_monochrome() {
            return Style::new().add_modifier(Modifier::ITALIC);
        }
        match self.preset {
            ThemePreset::HighContrast => Style::new()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::ITALIC),
            _ => Style::new()
                .fg(Color::Yellow)
                .add_modifier(Modifier::ITALIC),
        }
    }

    /// Secondary accent (running task, list markers, usage bars).
    #[must_use]
    pub const fn accent(self) -> Style {
        if self.is_monochrome() {
            return Style::new();
        }
        match self.preset {
            ThemePreset::Default | ThemePreset::Monochrome => Style::new().fg(Color::Cyan),
            ThemePreset::Ocean => Style::new().fg(Color::Blue),
            ThemePreset::Forest => Style::new().fg(Color::Green),
            ThemePreset::Amber => Style::new().fg(Color::Yellow),
            ThemePreset::HighContrast => Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        }
    }

    /// Emphasized accent (`Zeal:`, section headings, diff file headers).
    #[must_use]
    pub const fn accent_bold(self) -> Style {
        if self.is_monochrome() {
            return Style::new()
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED);
        }
        match self.preset {
            ThemePreset::Default | ThemePreset::Monochrome => {
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
            }
            ThemePreset::Ocean => Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD),
            ThemePreset::Forest => Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
            ThemePreset::Amber => Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            ThemePreset::HighContrast => Style::new()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED),
        }
    }

    /// Informational review finding.
    #[must_use]
    pub const fn accent_italic(self) -> Style {
        if self.is_monochrome() {
            return Style::new().add_modifier(Modifier::ITALIC);
        }
        match self.preset {
            ThemePreset::Default | ThemePreset::Monochrome => {
                Style::new().fg(Color::Cyan).add_modifier(Modifier::ITALIC)
            }
            ThemePreset::Ocean => Style::new().fg(Color::Blue).add_modifier(Modifier::ITALIC),
            ThemePreset::Forest => Style::new().fg(Color::Green).add_modifier(Modifier::ITALIC),
            ThemePreset::Amber => Style::new()
                .fg(Color::Yellow)
                .add_modifier(Modifier::ITALIC),
            ThemePreset::HighContrast => Style::new()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::ITALIC),
        }
    }

    /// Emphasized side-chat assistant label (`A:`).
    #[must_use]
    pub const fn side_accent_bold(self) -> Style {
        if self.is_monochrome() {
            return Style::new().add_modifier(Modifier::BOLD);
        }
        match self.preset {
            ThemePreset::Ocean | ThemePreset::Forest => {
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
            }
            ThemePreset::HighContrast => Style::new()
                .fg(Color::Magenta)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED),
            _ => Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD),
        }
    }

    /// Markdown heading style by level (`1..=6`).
    #[must_use]
    pub const fn heading(self, level: usize) -> Style {
        if self.is_monochrome() {
            return if level == 1 {
                Style::new()
                    .add_modifier(Modifier::BOLD)
                    .add_modifier(Modifier::UNDERLINED)
            } else {
                Style::new().add_modifier(Modifier::BOLD)
            };
        }
        match (self.preset, level) {
            (ThemePreset::Ocean, 1) => Style::new()
                .fg(Color::Blue)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED),
            (ThemePreset::Ocean, 2) => Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            (ThemePreset::Forest, 1) => Style::new()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED),
            (ThemePreset::Forest, 2) => Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            (ThemePreset::Amber, 1) => Style::new()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED),
            (ThemePreset::Amber, 2) => Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD),
            (ThemePreset::HighContrast, 1) => Style::new()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED),
            (ThemePreset::HighContrast, 2) => Style::new()
                .fg(Color::Blue)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED),
            (ThemePreset::HighContrast, _) => Style::new()
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED),
            (_, 1) => Style::new()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED),
            (_, 2) => Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD),
            (_, _) => Style::new().add_modifier(Modifier::BOLD),
        }
    }

    /// Inline Markdown code span.
    #[must_use]
    pub const fn inline_code(self) -> Style {
        if self.is_monochrome() {
            return Style::new().add_modifier(Modifier::UNDERLINED);
        }
        match self.preset {
            ThemePreset::Ocean => Style::new().fg(Color::Cyan),
            ThemePreset::Forest => Style::new().fg(Color::Green),
            ThemePreset::Amber => Style::new().fg(Color::Magenta),
            ThemePreset::HighContrast => Style::new()
                .fg(Color::Yellow)
                .add_modifier(Modifier::UNDERLINED),
            ThemePreset::Default | ThemePreset::Monochrome => Style::new().fg(Color::Yellow),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_theme_styles(theme: Theme) -> Vec<(&'static str, Style)> {
        vec![
            ("text", theme.text()),
            ("bold", theme.bold()),
            ("detail", theme.detail()),
            ("muted", theme.muted()),
            ("status_bar", theme.status_bar()),
            ("selected", theme.selected()),
            ("selected_warning", theme.selected_warning()),
            ("inactive_tab", theme.inactive_tab()),
            ("border_focus", theme.border_focus()),
            ("border_warning", theme.border_warning()),
            ("border_side", theme.border_side()),
            ("success", theme.success()),
            ("success_bold", theme.success_bold()),
            ("error", theme.error()),
            ("error_italic", theme.error_italic()),
            ("warning", theme.warning()),
            ("warning_bold", theme.warning_bold()),
            ("warning_italic", theme.warning_italic()),
            ("accent", theme.accent()),
            ("accent_bold", theme.accent_bold()),
            ("accent_italic", theme.accent_italic()),
            ("side_accent_bold", theme.side_accent_bold()),
            ("heading_1", theme.heading(1)),
            ("heading_2", theme.heading(2)),
            ("heading_3", theme.heading(3)),
            ("inline_code", theme.inline_code()),
        ]
    }

    #[test]
    fn color_mode_respects_no_color_and_term_dumb() {
        // Nonempty NO_COLOR disables color regardless of its content.
        assert_eq!(ColorMode::from_env(Some("1"), None), ColorMode::Monochrome);
        assert_eq!(
            ColorMode::from_env(Some("0"), Some("xterm-256color")),
            ColorMode::Monochrome
        );
        assert_eq!(
            ColorMode::from_env(Some("false"), Some("xterm")),
            ColorMode::Monochrome
        );

        // Empty NO_COLOR="" preserves color per no-color.org.
        assert_eq!(ColorMode::from_env(Some(""), None), ColorMode::Color);
        assert_eq!(
            ColorMode::from_env(Some(""), Some("xterm-256color")),
            ColorMode::Color
        );

        // Unset NO_COLOR on Windows Terminal (TERM unset) and Unix xterm preserves color.
        assert_eq!(ColorMode::from_env(None, None), ColorMode::Color);
        assert_eq!(
            ColorMode::from_env(None, Some("xterm-256color")),
            ColorMode::Color
        );

        // TERM=dumb disables color even when NO_COLOR is unset or empty.
        assert_eq!(
            ColorMode::from_env(None, Some("dumb")),
            ColorMode::Monochrome
        );
        assert_eq!(
            ColorMode::from_env(Some(""), Some("DUMB")),
            ColorMode::Monochrome
        );
    }

    #[test]
    fn monochrome_theme_emits_no_explicit_colors_and_preserves_focus_modifiers() {
        let theme = Theme::monochrome();
        assert!(theme.is_monochrome());

        for (name, style) in all_theme_styles(theme) {
            assert!(
                matches!(style.fg, None | Some(Color::Reset)),
                "monochrome style `{name}` must not set explicit fg: {style:?}"
            );
            assert!(
                matches!(style.bg, None | Some(Color::Reset)),
                "monochrome style `{name}` must not set explicit bg: {style:?}"
            );
        }

        assert!(theme.status_bar().add_modifier.contains(Modifier::REVERSED));
        assert!(theme.selected().add_modifier.contains(Modifier::REVERSED));
        assert!(
            theme
                .selected_warning()
                .add_modifier
                .contains(Modifier::REVERSED | Modifier::UNDERLINED)
        );
        assert!(theme.border_focus().add_modifier.contains(Modifier::BOLD));
        assert!(theme.border_warning().add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn color_theme_avoids_unreadable_foregrounds_on_light_and_dark_palettes() {
        for preset in ThemePreset::ALL {
            let theme = Theme::color().with_preset(preset);
            if preset == ThemePreset::Monochrome {
                assert!(theme.is_monochrome());
                continue;
            }
            assert!(!theme.is_monochrome(), "{preset:?}");

            for (name, style) in all_theme_styles(theme) {
                let has_explicit_bg = !matches!(style.bg, None | Some(Color::Reset));
                if let Some(fg) = style.fg
                    && !has_explicit_bg
                {
                    assert!(
                        !matches!(
                            fg,
                            Color::White
                                | Color::Black
                                | Color::Gray
                                | Color::DarkGray
                                | Color::LightRed
                                | Color::LightGreen
                                | Color::LightYellow
                                | Color::LightBlue
                                | Color::LightMagenta
                                | Color::LightCyan
                        ),
                        "preset {preset:?} style `{name}` uses unreadable fg {fg:?} on default background"
                    );
                }
            }
        }
    }

    #[test]
    fn every_preset_respects_monochrome_and_preset_monochrome_emits_no_colors() {
        for preset in ThemePreset::ALL {
            let forced_mono = Theme::monochrome().with_preset(preset);
            assert!(forced_mono.is_monochrome(), "{preset:?}");
            for (name, style) in all_theme_styles(forced_mono) {
                assert!(
                    matches!(style.fg, None | Some(Color::Reset)),
                    "mono+{preset:?} `{name}` leaked fg: {style:?}"
                );
                assert!(
                    matches!(style.bg, None | Some(Color::Reset)),
                    "mono+{preset:?} `{name}` leaked bg: {style:?}"
                );
            }
            assert!(
                forced_mono
                    .selected()
                    .add_modifier
                    .contains(Modifier::REVERSED),
                "{preset:?}"
            );
            assert!(
                forced_mono
                    .selected_warning()
                    .add_modifier
                    .contains(Modifier::REVERSED | Modifier::UNDERLINED),
                "{preset:?}"
            );
            assert!(
                forced_mono
                    .border_focus()
                    .add_modifier
                    .contains(Modifier::BOLD),
                "{preset:?}"
            );
        }

        let preset_mono = Theme::color().with_preset(ThemePreset::Monochrome);
        assert!(preset_mono.is_monochrome());
        for (name, style) in all_theme_styles(preset_mono) {
            assert!(
                matches!(style.fg, None | Some(Color::Reset)),
                "monochrome preset `{name}` leaked fg: {style:?}"
            );
            assert!(
                matches!(style.bg, None | Some(Color::Reset)),
                "monochrome preset `{name}` leaked bg: {style:?}"
            );
        }
    }

    #[test]
    fn color_presets_are_distinct_and_cycle_cleanly() {
        let default = Theme::color();
        for preset in [
            ThemePreset::Ocean,
            ThemePreset::Forest,
            ThemePreset::Amber,
            ThemePreset::HighContrast,
        ] {
            let themed = Theme::color().with_preset(preset);
            assert_ne!(
                all_theme_styles(themed),
                all_theme_styles(default),
                "{preset:?} must differ from Default"
            );
        }

        let amber = Theme::color().with_preset(ThemePreset::Amber);
        assert_ne!(amber.selected(), amber.selected_warning());

        let high = Theme::color().with_preset(ThemePreset::HighContrast);
        assert!(high.muted().add_modifier.contains(Modifier::ITALIC));
        assert!(!high.muted().add_modifier.contains(Modifier::DIM));

        // Unknown names fall back to Default; next() visits all 6 presets and wraps.
        assert_eq!(ThemePreset::from_name("unknown"), ThemePreset::Default);
        let mut current = ThemePreset::Default;
        for expected in ThemePreset::ALL {
            assert_eq!(current, expected);
            assert_eq!(ThemePreset::from_name(current.as_str()), expected);
            current = current.next();
        }
        assert_eq!(current, ThemePreset::Default);
    }
}
