//! What Settings -> About & Updates says about this program.

const RELEASES: &str = "https://github.com/P541M/zeal/releases";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BuildChannel {
    #[default]
    Stable,
    Nightly,
    /// Built without an update key, so not one of the published releases.
    Source,
}

impl BuildChannel {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stable => "Stable",
            Self::Nightly => "Nightly",
            Self::Source => "Source build",
        }
    }
}

/// Facts fixed when the program was built or installed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuildInfo {
    pub version: String,
    pub channel: BuildChannel,
    pub commit: Option<String>,
    pub date: Option<String>,
    pub target: String,
    /// Name and upgrade command of the package manager that owns the program.
    pub package_manager: Option<(String, String)>,
}

impl BuildInfo {
    /// `channel` is the `ZEAL_BUILD_CHANNEL` of the build.
    #[must_use]
    pub fn new(
        version: &str,
        channel: &str,
        commit: Option<&str>,
        date: Option<&str>,
        has_update_key: bool,
        target: &str,
        package_manager: Option<(&str, &str)>,
    ) -> Self {
        // These reach the clipboard: keep them to what a version or hash holds.
        let token = |raw: Option<&str>| {
            let kept: String = raw
                .unwrap_or_default()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                .take(40)
                .collect();
            (!kept.is_empty()).then_some(kept)
        };
        Self {
            version: version.to_string(),
            channel: match channel {
                "nightly" => BuildChannel::Nightly,
                _ if has_update_key => BuildChannel::Stable,
                _ => BuildChannel::Source,
            },
            commit: token(commit),
            date: token(date),
            target: target.to_string(),
            package_manager: package_manager
                .map(|(name, command)| (name.to_string(), command.to_string())),
        }
    }

    /// Commit and date, as far as the build recorded them.
    #[must_use]
    pub fn metadata(&self) -> Option<String> {
        let parts: Vec<&str> = [&self.commit, &self.date]
            .into_iter()
            .filter_map(|part| part.as_deref())
            .collect();
        (!parts.is_empty()).then(|| parts.join(" "))
    }

    /// The text to paste into a bug report. Holds no paths or account details.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut text = format!("Zeal {}\nChannel: {}", self.version, self.channel.label());
        if let Some(metadata) = self.metadata() {
            text.push_str(&format!("\nBuild: {metadata}"));
        }
        let install = self
            .package_manager
            .as_ref()
            .map_or("Direct", |(name, _)| name);
        text.push_str(&format!("\nPlatform: {}\nInstall: {install}", self.target));
        text
    }

    /// Notes of the newer version `latest`, or else of this build.
    #[must_use]
    pub fn release_notes_url(&self, latest: Option<&str>) -> String {
        // The version came over the wire, so only digits and dots go into the address.
        let latest = latest.filter(|version| {
            !version.is_empty() && version.chars().all(|c| c.is_ascii_digit() || c == '.')
        });
        match (latest, self.channel) {
            (Some(version), _) => format!("{RELEASES}/tag/v{version}"),
            (None, BuildChannel::Stable) => format!("{RELEASES}/tag/v{}", self.version),
            (None, BuildChannel::Nightly) => format!("{RELEASES}/tag/nightly"),
            (None, BuildChannel::Source) => RELEASES.to_string(),
        }
    }
}
