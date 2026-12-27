//! Bundled open-source (SIL OFL) UI and monospace font registry for `zeal-gui`.

use std::borrow::Cow;

/// Bundled UI sans-serif font family options.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum UiFontPreset {
    #[default]
    Geist,
    Inter,
    IbmPlexSans,
    System,
}

impl UiFontPreset {
    /// Ordered list of UI font options shown in Settings → Appearance.
    pub const ALL: [Self; 4] = [Self::Geist, Self::Inter, Self::IbmPlexSans, Self::System];

    /// Parses the `config.toml` value (`"geist"`, `"inter"`, `"ibm_plex_sans"`, `"system"`).
    #[must_use]
    pub fn from_config_str(value: &str) -> Self {
        match value {
            "inter" => Self::Inter,
            "ibm_plex_sans" => Self::IbmPlexSans,
            "system" => Self::System,
            _ => Self::Geist,
        }
    }

    /// Returns the canonical `config.toml` string value.
    #[must_use]
    pub const fn as_config_str(self) -> &'static str {
        match self {
            Self::Geist => "geist",
            Self::Inter => "inter",
            Self::IbmPlexSans => "ibm_plex_sans",
            Self::System => "system",
        }
    }

    /// Human-readable display label for Settings.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Geist => "Geist",
            Self::Inter => "Inter",
            Self::IbmPlexSans => "IBM Plex Sans",
            Self::System => "System Default",
        }
    }

    /// GPUI `font_family` name, or `None` to inherit the native OS system font.
    #[must_use]
    pub const fn font_family(self) -> Option<&'static str> {
        match self {
            Self::Geist => Some("Geist"),
            Self::Inter => Some("Inter"),
            Self::IbmPlexSans => Some("IBM Plex Sans"),
            Self::System => None,
        }
    }
}

/// Bundled monospace font family options for code viewer, diffs, and terminal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum MonoFontPreset {
    #[default]
    GeistMono,
    JetBrainsMono,
    CommitMono,
    IbmPlexMono,
    System,
}

impl MonoFontPreset {
    /// Ordered list of monospace font options shown in Settings → Appearance.
    pub const ALL: [Self; 5] = [
        Self::GeistMono,
        Self::JetBrainsMono,
        Self::CommitMono,
        Self::IbmPlexMono,
        Self::System,
    ];

    /// Parses the `config.toml` value (`"geist_mono"`, `"jetbrains_mono"`,
    /// `"commit_mono"`, `"ibm_plex_mono"`, `"system"`).
    #[must_use]
    pub fn from_config_str(value: &str) -> Self {
        match value {
            "jetbrains_mono" => Self::JetBrainsMono,
            "commit_mono" => Self::CommitMono,
            "ibm_plex_mono" => Self::IbmPlexMono,
            "system" => Self::System,
            _ => Self::GeistMono,
        }
    }

    /// Returns the canonical `config.toml` string value.
    #[must_use]
    pub const fn as_config_str(self) -> &'static str {
        match self {
            Self::GeistMono => "geist_mono",
            Self::JetBrainsMono => "jetbrains_mono",
            Self::CommitMono => "commit_mono",
            Self::IbmPlexMono => "ibm_plex_mono",
            Self::System => "system",
        }
    }

    /// Human-readable display label for Settings.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::GeistMono => "Geist Mono",
            Self::JetBrainsMono => "JetBrains Mono",
            Self::CommitMono => "Commit Mono",
            Self::IbmPlexMono => "IBM Plex Mono",
            Self::System => "System Mono",
        }
    }

    /// GPUI `font_family` name for code, diffs, and embedded terminals.
    #[must_use]
    pub const fn font_family(self) -> &'static str {
        match self {
            Self::GeistMono => "Geist Mono",
            Self::JetBrainsMono => "JetBrains Mono",
            Self::CommitMono => "CommitMono",
            Self::IbmPlexMono => "IBM Plex Mono",
            Self::System => SYSTEM_MONO_FONT,
        }
    }
}

#[cfg(target_os = "windows")]
pub(crate) const SYSTEM_MONO_FONT: &str = "Consolas";
#[cfg(target_os = "macos")]
pub(crate) const SYSTEM_MONO_FONT: &str = "Menlo";
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub(crate) const SYSTEM_MONO_FONT: &str = "DejaVu Sans Mono";

const BUNDLED_FONT_BLOBS: &[&[u8]] = &[
    // Geist (UI default)
    include_bytes!("../assets/fonts/Geist-Regular.ttf"),
    include_bytes!("../assets/fonts/Geist-Medium.ttf"),
    include_bytes!("../assets/fonts/Geist-SemiBold.ttf"),
    // Inter (UI)
    include_bytes!("../assets/fonts/Inter-Variable.ttf"),
    // IBM Plex Sans (UI)
    include_bytes!("../assets/fonts/IBMPlexSans-Variable.ttf"),
    // Geist Mono (Code/Terminal default)
    include_bytes!("../assets/fonts/GeistMono-Regular.ttf"),
    include_bytes!("../assets/fonts/GeistMono-Medium.ttf"),
    // JetBrains Mono (Code/Terminal)
    include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Medium.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Italic.ttf"),
    // Commit Mono (Code/Terminal)
    include_bytes!("../assets/fonts/CommitMono-400-Regular.ttf"),
    include_bytes!("../assets/fonts/CommitMono-400-Italic.ttf"),
    include_bytes!("../assets/fonts/CommitMono-700-Regular.ttf"),
    // IBM Plex Mono (Code/Terminal)
    include_bytes!("../assets/fonts/IBMPlexMono-Regular.ttf"),
    include_bytes!("../assets/fonts/IBMPlexMono-Medium.ttf"),
    include_bytes!("../assets/fonts/IBMPlexMono-Italic.ttf"),
];

/// Registers all bundled OFL font families into GPUI's text system on startup.
pub(crate) fn register_bundled_fonts(cx: &mut gpui::App) {
    let fonts: Vec<Cow<'static, [u8]>> = BUNDLED_FONT_BLOBS
        .iter()
        .map(|bytes| Cow::Borrowed(*bytes))
        .collect();
    if let Err(err) = cx.text_system().add_fonts(fonts) {
        tracing::warn!(error = %err, "failed to register bundled fonts");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_bundled_fonts_have_valid_sfnt_headers() {
        assert_eq!(BUNDLED_FONT_BLOBS.len(), 16);
        for blob in BUNDLED_FONT_BLOBS {
            assert!(blob.len() > 1024);
            let magic = &blob[0..4];
            assert!(
                magic == [0x00, 0x01, 0x00, 0x00] || magic == b"OTTO" || magic == b"true",
                "unexpected font magic bytes: {magic:?}"
            );
        }
    }

    #[test]
    fn font_presets_roundtrip_config_strings() {
        for preset in UiFontPreset::ALL {
            assert_eq!(
                UiFontPreset::from_config_str(preset.as_config_str()),
                preset
            );
        }
        for preset in MonoFontPreset::ALL {
            assert_eq!(
                MonoFontPreset::from_config_str(preset.as_config_str()),
                preset
            );
        }
    }
}
