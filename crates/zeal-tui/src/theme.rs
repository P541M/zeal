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

/// Semantic style palette for all `zeal-tui` surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Theme {
    mode: ColorMode,
}

impl Theme {
    /// Creates a [`Theme`] by inspecting `NO_COLOR` and `TERM`.
    #[must_use]
    pub fn detect() -> Self {
        Self {
            mode: ColorMode::detect(),
        }
    }

    /// Creates a [`Theme`] for the given [`ColorMode`].
    #[must_use]
    pub const fn new(mode: ColorMode) -> Self {
        Self { mode }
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

    /// Returns `true` when explicit ANSI colors are disabled.
    #[must_use]
    pub const fn is_monochrome(self) -> bool {
        self.mode.is_monochrome()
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
    #[must_use]
    pub const fn muted(self) -> Style {
        Style::new().add_modifier(Modifier::DIM)
    }

    /// Top status bar style.
    #[must_use]
    pub const fn status_bar(self) -> Style {
        match self.mode {
            ColorMode::Color => Style::new()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
            ColorMode::Monochrome => Style::new()
                .add_modifier(Modifier::REVERSED)
                .add_modifier(Modifier::BOLD),
        }
    }

    /// Highlighted list item or active tab.
    #[must_use]
    pub const fn selected(self) -> Style {
        match self.mode {
            ColorMode::Color => Style::new()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
            ColorMode::Monochrome => Style::new()
                .add_modifier(Modifier::REVERSED)
                .add_modifier(Modifier::BOLD),
        }
    }

    /// Highlighted list item awaiting destructive confirmation (e.g. rewind).
    #[must_use]
    pub const fn selected_warning(self) -> Style {
        match self.mode {
            ColorMode::Color => Style::new()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
            ColorMode::Monochrome => Style::new()
                .add_modifier(Modifier::REVERSED)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED),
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
        match self.mode {
            ColorMode::Color => Style::new().fg(Color::Cyan),
            ColorMode::Monochrome => Style::new().add_modifier(Modifier::BOLD),
        }
    }

    /// Warning, permission-approval, or workspace-trust border.
    #[must_use]
    pub const fn border_warning(self) -> Style {
        match self.mode {
            ColorMode::Color => Style::new().fg(Color::Yellow),
            ColorMode::Monochrome => Style::new().add_modifier(Modifier::BOLD),
        }
    }

    /// Side-chat panel border.
    #[must_use]
    pub const fn border_side(self) -> Style {
        match self.mode {
            ColorMode::Color => Style::new().fg(Color::Magenta),
            ColorMode::Monochrome => Style::new().add_modifier(Modifier::BOLD),
        }
    }

    /// Positive status (completed tool, added diff line, active skill, set key).
    #[must_use]
    pub const fn success(self) -> Style {
        match self.mode {
            ColorMode::Color => Style::new().fg(Color::Green),
            ColorMode::Monochrome => Style::new(),
        }
    }

    /// Emphasized positive label (`You:`, `Q:`, approval hotkeys).
    #[must_use]
    pub const fn success_bold(self) -> Style {
        match self.mode {
            ColorMode::Color => Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
            ColorMode::Monochrome => Style::new().add_modifier(Modifier::BOLD),
        }
    }

    /// Error or failure status (failed tool, removed diff line, invalid skill).
    #[must_use]
    pub const fn error(self) -> Style {
        match self.mode {
            ColorMode::Color => Style::new().fg(Color::Red),
            ColorMode::Monochrome => Style::new().add_modifier(Modifier::BOLD),
        }
    }

    /// Critical review finding.
    #[must_use]
    pub const fn error_italic(self) -> Style {
        match self.mode {
            ColorMode::Color => Style::new().fg(Color::Red).add_modifier(Modifier::ITALIC),
            ColorMode::Monochrome => Style::new()
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::ITALIC),
        }
    }

    /// Warning, pending, or attention status.
    #[must_use]
    pub const fn warning(self) -> Style {
        match self.mode {
            ColorMode::Color => Style::new().fg(Color::Yellow),
            ColorMode::Monochrome => Style::new().add_modifier(Modifier::UNDERLINED),
        }
    }

    /// Emphasized warning or approval label (`System:`, pending tool name).
    #[must_use]
    pub const fn warning_bold(self) -> Style {
        match self.mode {
            ColorMode::Color => Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            ColorMode::Monochrome => Style::new()
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED),
        }
    }

    /// Warning review finding.
    #[must_use]
    pub const fn warning_italic(self) -> Style {
        match self.mode {
            ColorMode::Color => Style::new()
                .fg(Color::Yellow)
                .add_modifier(Modifier::ITALIC),
            ColorMode::Monochrome => Style::new().add_modifier(Modifier::ITALIC),
        }
    }

    /// Secondary accent (running task, list markers, usage bars).
    #[must_use]
    pub const fn accent(self) -> Style {
        match self.mode {
            ColorMode::Color => Style::new().fg(Color::Cyan),
            ColorMode::Monochrome => Style::new(),
        }
    }

    /// Emphasized accent (`Zeal:`, section headings, diff file headers).
    #[must_use]
    pub const fn accent_bold(self) -> Style {
        match self.mode {
            ColorMode::Color => Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ColorMode::Monochrome => Style::new()
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED),
        }
    }

    /// Informational review finding.
    #[must_use]
    pub const fn accent_italic(self) -> Style {
        match self.mode {
            ColorMode::Color => Style::new().fg(Color::Cyan).add_modifier(Modifier::ITALIC),
            ColorMode::Monochrome => Style::new().add_modifier(Modifier::ITALIC),
        }
    }

    /// Emphasized side-chat assistant label (`A:`).
    #[must_use]
    pub const fn side_accent_bold(self) -> Style {
        match self.mode {
            ColorMode::Color => Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD),
            ColorMode::Monochrome => Style::new().add_modifier(Modifier::BOLD),
        }
    }

    /// Markdown heading style by level (`1..=6`).
    #[must_use]
    pub const fn heading(self, level: usize) -> Style {
        match (self.mode, level) {
            (ColorMode::Color, 1) => Style::new()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED),
            (ColorMode::Color, 2) => Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD),
            (ColorMode::Color, _) => Style::new().add_modifier(Modifier::BOLD),
            (ColorMode::Monochrome, 1) => Style::new()
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED),
            (ColorMode::Monochrome, _) => Style::new().add_modifier(Modifier::BOLD),
        }
    }

    /// Inline Markdown code span.
    #[must_use]
    pub const fn inline_code(self) -> Style {
        match self.mode {
            ColorMode::Color => Style::new().fg(Color::Yellow),
            ColorMode::Monochrome => Style::new().add_modifier(Modifier::UNDERLINED),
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
        let theme = Theme::color();
        assert!(!theme.is_monochrome());

        for (name, style) in all_theme_styles(theme) {
            let has_explicit_bg = !matches!(style.bg, None | Some(Color::Reset));
            if let Some(fg) = style.fg {
                if !has_explicit_bg {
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
                        "color style `{name}` uses unreadable fg {fg:?} on default background"
                    );
                }
            }
        }
    }
}
