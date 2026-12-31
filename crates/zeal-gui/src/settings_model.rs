//! Pure, headless-testable state models for GPUI Settings, the 90-day Profile
//! Heatmap, Skills Hub (`SKILL.md` validation & New Skill form), comment-preserving
//! `config.toml` editing, and CSV/JSON usage export.

use crate::actions::{reveal_hidden_characters, sanitize_single_line};
use crate::right_pane::normalize_workspace_key;
use crate::text_cursor::TextCursor;
use std::fmt;
use zeal_core::config::{ReviewComparison, ReviewDefaults};
use zeal_core::{
    DEFAULT_NEW_TAB_URL, ProviderId, ZealConfig, add_account_toml, set_account_toml,
    set_provider_enabled_toml,
};
use zeal_protocol::{
    ApiKeySource, AuditLogEntry, BackendKind, BrowserHistoryEntry, ClientCommand,
    DailyActivityBucket, DetectedBrowser, DetectedShell, DiskUsageReport, ExtensionScope,
    GitHubAccountSummary, KeptWorktree, LlmProviderKind, McpServerInfo, MemoryEntry, PluginInfo,
    ProfileStats, ProviderKeyStatus, PullDiscoveryPolicy, RepoPullDiscovery, SandboxSupport,
    SecretText, SkillInfo, SkillState, UsageRow, WorktreeLocation, redact_secrets,
};

/// Longest time that the daemon reports usage for.
const MAX_USAGE_DAYS: u32 = 3650;

/// Minimum number of week columns rendered in the Profile activity heatmap (~180 days).
pub const MIN_HEATMAP_WEEKS: usize = 26;

/// Weekday row labels ordered Monday through Sunday.
pub const WEEKDAY_LABELS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// Supported Profile / Usage lookback windows (`0` means all time).
pub const PROFILE_RANGES: [(u32, &str); 5] = [
    (7, "7d"),
    (30, "30d"),
    (90, "90d"),
    (180, "180d"),
    (0, "All"),
];

/// Maximum accepted size of a single `SKILL.md` file (matches `zeal-core`).
const MAX_SKILL_BYTES: usize = 64 * 1024;
const MAX_SKILL_NAME_CHARS: usize = 64;
const MAX_SKILL_DESC_CHARS: usize = 1024;

/// Logical sidebar groups organizing the Settings sections to reduce clutter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsGroup {
    General,
    Intelligence,
    Browser,
    Workspace,
    Extensions,
    Safety,
    System,
}

impl SettingsGroup {
    /// Ordered list of all Settings sidebar groups.
    pub const ALL: [Self; 7] = [
        Self::General,
        Self::Intelligence,
        Self::Workspace,
        Self::Browser,
        Self::Extensions,
        Self::Safety,
        Self::System,
    ];

    /// Calm display title rendered above each sidebar group.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::General => "Personal",
            Self::Intelligence => "Agents",
            Self::Browser => "Browser",
            Self::Workspace => "Workspace",
            Self::Extensions => "Extensions",
            Self::Safety => "Safety",
            Self::System => "System",
        }
    }
}

/// All sections listed in the Settings navigation rail.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SettingsSection {
    #[default]
    Profile,
    General,
    Appearance,
    Notifications,
    Models,
    Agents,
    SkillsHub,
    Plugins,
    McpServers,
    Permissions,
    Hooks,
    ContextMemory,
    BrowserPreview,
    Usage,
    Keybindings,
    DataStorage,
    Projects,
    ArchivedChats,
    GitWorktrees,
    FilesDiffs,
    Terminal,
    History,
    GitHub,
    Privacy,
    About,
}

impl SettingsSection {
    pub(crate) fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|page| *page == self)
            .unwrap_or_default()
    }

    pub(crate) fn entry_row(self) -> Option<&'static str> {
        let _ = self;
        None
    }

    /// Ordered list of every Settings section shown in the left navigation rail.
    pub const ALL: [Self; 25] = [
        Self::General,
        Self::Appearance,
        Self::Profile,
        Self::Notifications,
        Self::Keybindings,
        Self::Models,
        Self::Agents,
        Self::ContextMemory,
        Self::Projects,
        Self::GitWorktrees,
        Self::FilesDiffs,
        Self::Terminal,
        Self::ArchivedChats,
        Self::BrowserPreview,
        Self::History,
        Self::SkillsHub,
        Self::Plugins,
        Self::McpServers,
        Self::Hooks,
        Self::GitHub,
        Self::Permissions,
        Self::Privacy,
        Self::Usage,
        Self::DataStorage,
        Self::About,
    ];

    /// Sidebar group that this section belongs to.
    #[must_use]
    pub const fn group(self) -> SettingsGroup {
        match self {
            Self::Profile
            | Self::General
            | Self::Appearance
            | Self::Notifications
            | Self::Keybindings => SettingsGroup::General,
            Self::Models | Self::Agents | Self::ContextMemory => SettingsGroup::Intelligence,
            Self::SkillsHub | Self::Plugins | Self::McpServers | Self::Hooks | Self::GitHub => {
                SettingsGroup::Extensions
            }
            Self::BrowserPreview | Self::History => SettingsGroup::Browser,
            Self::Privacy | Self::Permissions => SettingsGroup::Safety,
            Self::About | Self::Usage | Self::DataStorage => SettingsGroup::System,
            Self::GitWorktrees
            | Self::FilesDiffs
            | Self::Terminal
            | Self::Projects
            | Self::ArchivedChats => SettingsGroup::Workspace,
        }
    }

    /// Display label rendered in the Settings sidebar and header.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::GitWorktrees => "Git & Worktrees",
            Self::FilesDiffs => "Files & Diffs",
            Self::Terminal => "Terminal",
            Self::History => "History & Site Data",
            Self::GitHub => "GitHub",
            Self::Privacy => "Privacy",
            Self::About => "About & Updates",
            Self::Profile => "Profile & Activity",
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Notifications => "Notifications",
            Self::Models => "Providers",
            Self::Agents => "Agent behavior",
            Self::SkillsHub => "Skills Hub",
            Self::Plugins => "Plugins",
            Self::McpServers => "MCP Servers",
            Self::Permissions => "Permissions",
            Self::Hooks => "Hooks",
            Self::ContextMemory => "Context & Memory",
            Self::BrowserPreview => "Browsing",
            Self::Usage => "Usage & Export",
            Self::Keybindings => "Shortcuts",
            Self::DataStorage => "Data & Storage",
            Self::Projects => "Projects",
            Self::ArchivedChats => "Archived Chats",
        }
    }

    /// Additional searchable setting keywords inside this section.
    #[must_use]
    pub const fn keywords(self) -> &'static str {
        match self {
            Self::FilesDiffs => "viewer review wrap line numbers tab width expand diffs preview",
            Self::Terminal => "shell cursor scrollback font",
            Self::History => "cookies profile clear site data history retention delete sign-ins",
            Self::GitHub => "github account review token repositories",
            Self::Privacy => "local storage screen sharing notification previews",
            Self::About => "about build version updates update channel release notes check",
            Self::Profile => "profile activity heatmap tokens sessions chats streak stats",
            Self::General => {
                "general default backend autonomy workspace logging daemon checkpoints setup send enter ctrl compact tool summaries right pane last tab sidebar grouping recent activity completed chats"
            }
            Self::Appearance => {
                "appearance theme mode dark light system window surface solid frosted glass accent color font size monospace density compact comfortable reduced motion"
            }
            Self::Notifications => {
                "notifications alerts sound desktop toast background unfocused focused completion error approval"
            }
            Self::Models => {
                "models & keys api keys keychain anthropic openai gemini claude codex provider available enable disable"
            }
            Self::Agents => {
                "agents subagents acp parallel concurrency default model prompt caching max output tokens max tool loop steps routing fallback"
            }
            Self::SkillsHub => "skills hub skill.md custom prompt new skill",
            Self::Plugins => "plugins extensions marketplace",
            Self::McpServers => "mcp model context protocol servers stdio http restart",
            Self::Permissions => {
                "permissions sandbox network allowlist hosts appcontainer syscall filter workspace trust audit log policy allow deny"
            }
            Self::Hooks => "hooks pre post tool lifecycle",
            Self::ContextMemory => "context memory compaction pin memories",
            Self::BrowserPreview => {
                "browser preview web automation chromium viewport headless profile allowed blocked origins javascript links search engine new tab start page zoom"
            }
            Self::Usage => "usage export csv json cost tokens analytics spend",
            Self::Keybindings => "keybindings shortcuts hotkeys keyboard",
            Self::GitWorktrees => {
                "git worktree location folder root github account pull request branch discovery"
            }
            Self::DataStorage => "data storage disk cleanup orphan worktrees database sqlite",
            Self::Projects => "projects workspace folders locate missing add open trust sidebar",
            Self::ArchivedChats => "archived chats restore history conversations",
        }
    }

    /// Only static UI copy is searchable. Never include configuration or account values.
    #[must_use]
    pub fn results(query: &str) -> Vec<(Self, Option<&'static str>)> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Self::ALL.into_iter().map(|page| (page, None)).collect();
        }
        let mut hits = Vec::new();
        for page in Self::ALL {
            let rows: &[&str] = match page {
                Self::General => &[
                    "Send messages with",
                    "Compact tool summaries",
                    "Close right pane with its last tab",
                    "Sidebar grouping",
                    "Hide completed chats",
                    "Log level",
                    "Daemon idle shutdown",
                    "Shadow Git checkpoints",
                    "Max checkpointed file size",
                    "Run setup",
                ],
                Self::Appearance => &[
                    "Theme mode",
                    "Theme preset",
                    "Window surface",
                    "Window opacity",
                    "Accent color",
                    "Interface font",
                    "Code & terminal font",
                    "Interface font size",
                    "Monospace font size",
                    "UI density",
                    "Reduced motion",
                ],
                Self::Notifications => &[
                    "Desktop notifications",
                    "Only when Zeal is in the background",
                    "Task and turn completed",
                    "Errors and failures",
                    "Permission approval required",
                ],
                Self::Models => &[
                    "Provider API keys",
                    "Subscription & CLI agents",
                    "Available for new chats",
                ],
                Self::Agents => &[
                    "Default model",
                    "Prompt caching",
                    "Max output tokens",
                    "Max tool loop steps",
                    "Max concurrent tasks",
                    "Max per backend",
                    "Require pre-merge cross-review",
                    "Fallback order",
                ],
                Self::Permissions => &[
                    "Permission audit log",
                    "Default autonomy mode",
                    "OS sandbox mode",
                    "Sandbox network access",
                    "Network allowlist",
                    "System call filter",
                    "Windows AppContainer (experimental)",
                ],
                Self::ContextMemory => &[
                    "Auto-compaction",
                    "Compaction threshold",
                    "Persistent memory",
                    "Tree-sitter repo map",
                    "LSP diagnostics",
                    "Memory browser",
                ],
                Self::GitWorktrees => &[
                    "Location",
                    "Comparison",
                    "This project",
                    "Base",
                    "Accounts and plugin",
                ],
                Self::FilesDiffs => &[
                    "Line numbers",
                    "Word wrap",
                    "Tab width",
                    "Open changed files",
                ],
                Self::Terminal => &[
                    "Default shell",
                    "Font size",
                    "Cursor style",
                    "Scrollback limit",
                ],
                Self::GitHub => &["GitHub accounts", "Write repositories"],
                Self::Hooks => &["Workspace trust gate", "Lifecycle stages"],
                Self::BrowserPreview => &[
                    "Open web links in",
                    "Search engine",
                    "New tab page",
                    "Default zoom",
                    "Browser tools",
                    "Viewport",
                    "Browser window",
                    "Ephemeral profile",
                    "Attach page errors",
                    "Allowed origins",
                    "Blocked origins",
                ],
                Self::History => &[
                    "Workspace browser profile",
                    "Clear browser profile",
                    "Browsing history",
                    "Save local browsing history",
                    "Retention",
                    "Clear history",
                ],
                Self::Privacy => &[
                    "Local data storage",
                    "Privacy mode",
                    "Notification previews",
                ],
                Self::DataStorage => &["Orphan worktree cleanup"],
                Self::Usage => &["Token & spend breakdown"],
                Self::About => &[
                    "Version info",
                    "Check for updates",
                    "Check for new versions",
                    "Update channel",
                    "Release notes",
                ],

                _ => &[],
            };

            for &row in rows {
                let alias = match row {
                    "Location" => "worktree root",
                    "Accent color" => "custom hex colour",
                    "Errors and failures" => "background task failed",
                    "Daemon idle shutdown" => "timeout",
                    "Browser window" => "headless visible",
                    "Check for new versions" => "updates channel",
                    "Attach page errors" => "capture console",
                    "Reduced motion" => "reduce animations",
                    "Interface font size" => "ui text size",
                    "Monospace font size" => "code size",
                    "Window opacity" => "transparency",
                    "Allowed origins" => "site rules",
                    "Theme mode" => "dark light system",
                    "Window surface" => "frosted glass solid",
                    "UI density" => "compact comfortable",
                    "Provider API keys" => "openai gemini anthropic keychain",
                    "Subscription & CLI agents" => "claude codex acp",
                    "Check for updates" => "check for new versions update",
                    "Permission audit log" => "audit filter",
                    "Token & spend breakdown" => "csv json export",
                    "Orphan worktree cleanup" => "clean unused",
                    "Auto-compaction" => "compact",
                    "Desktop notifications" => "toast",
                    _ => "",
                };
                let terms = format!("{} {alias}", row.to_lowercase());
                if q.split_whitespace().all(|word| terms.contains(word)) {
                    hits.push((page, Some(row)));
                }
            }
            if page.matches_query(&q) {
                hits.push((page, None));
            }
        }
        hits.sort_by_key(|(page, row)| {
            let exact = row.unwrap_or(page.label()).eq_ignore_ascii_case(&q)
                || row.is_none()
                    && matches!(
                        (page, q.as_str()),
                        (Self::BrowserPreview, "browser")
                            | (Self::Agents, "agents")
                            | (Self::Models, "models & keys")
                            | (Self::Keybindings, "keybindings")
                    );
            let page_prefix = row.is_none() && page.label().to_lowercase().starts_with(&q);
            (!exact, !page_prefix, row.is_none())
        });
        hits
    }

    /// Returns `true` if every whitespace-separated token in `query` matches
    /// either this section's display label or its searchable setting keywords.
    #[must_use]
    pub fn matches_query(self, query: &str) -> bool {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return true;
        }
        let label_lower = self.label().to_lowercase();
        let kw_lower = self.keywords();
        trimmed.split_whitespace().all(|tok| {
            let tok = tok.to_lowercase();
            label_lower.contains(&tok) || kw_lower.contains(&tok)
        })
    }
}

/// What the Git & Worktrees page shows about the current project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitPreferences {
    pub worktrees: WorktreeLocation,
    /// GitHub repository of the project.
    pub origin: Option<(String, String)>,
    /// Stored discovery choices of all repositories.
    pub repos: Vec<RepoPullDiscovery>,
}

impl GitPreferences {
    #[must_use]
    pub fn policy(&self, owner: &str, repo: &str) -> PullDiscoveryPolicy {
        self.repos
            .iter()
            .find(|choice| {
                choice.owner.eq_ignore_ascii_case(owner) && choice.repo.eq_ignore_ascii_case(repo)
            })
            .map_or(PullDiscoveryPolicy::PerChat, |choice| choice.policy)
    }
}

/// Active text field focus inside the Settings overlay.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SettingsFocus {
    #[default]
    None,
    SectionSearch,
    RawToml,
    ApiKey(LlmProviderKind),
    AccountName,
    AccountFolder,
    SkillEditor,
    NewSkillName,
    NewSkillDescription,
    NewSkillBody,
    AccentHex,
    DefaultModel,
    AllowlistHost,
    MemoryFilter,
    HistorySearch,
    AuditFilter,
    AllowedOrigin,
    BlockedOrigin,
    ProjectSearch,
    ArchiveSearch,
    NewTabUrl,
    SkillsSearch,
    PluginsSearch,
    McpSearch,
    HooksSearch,
    GitHubSearch,
}

/// The history retention choices, in days.
pub const RETENTION_CHOICES: [u16; 4] = [7, 30, 90, 365];

/// A deletion of history that needs a second click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryDeletion {
    Entry(i64),
    All,
    /// A shorter retention, which deletes the older entries.
    Retention(u16),
}

/// The zoom steps of the browser's pages, in percent.
pub const ZOOM_LEVELS: [u16; 11] = [50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200];

/// The step after `current` upwards or downwards, also from a value between two steps.
/// `None` at the end.
#[must_use]
pub fn next_zoom(current: u16, up: bool) -> Option<u16> {
    if up {
        ZOOM_LEVELS.into_iter().find(|level| *level > current)
    } else {
        ZOOM_LEVELS.into_iter().rev().find(|level| *level < current)
    }
}

/// What `[browser] new_tab_url` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewTabChoice {
    Google,
    Blank,
    Custom,
}

/// The saved address for new tabs, if it is one of the user's own.
fn saved_custom_url(url: &str) -> &str {
    if url == DEFAULT_NEW_TAB_URL || url == "about:blank" {
        ""
    } else {
        url
    }
}

/// One of the two address lists of `[browser]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OriginList {
    Allowed,
    Blocked,
}

impl OriginList {
    const fn key(self) -> &'static str {
        match self {
            Self::Allowed => "allowed_origins",
            Self::Blocked => "blocked_origins",
        }
    }
}

/// One entry of the browser selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserChoice {
    pub label: String,
    /// The value of `[browser] executable`; `None` is automatic.
    pub path: Option<String>,
    pub selected: bool,
}

/// One entry of the terminal default shell selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellChoice {
    pub label: String,
    /// The value saved to `[terminal] shell`; `None` removes the key (system default).
    pub id: Option<String>,
    /// Resolved trusted executable path for a detected shell.
    pub path: Option<String>,
    pub selected: bool,
}

fn shell_matches_configured(shell: &DetectedShell, configured: &str) -> bool {
    shell.id.eq_ignore_ascii_case(configured)
        || if cfg!(windows) {
            shell.path.eq_ignore_ascii_case(configured)
        } else {
            shell.path == configured
        }
}

/// A quick check of a typed origin. The daemon decides what an entry may be.
pub fn check_origin_entry(text: &str) -> Result<(), String> {
    let entry = text.trim();
    if entry.is_empty() {
        Err("Type a host or host:port first.".to_string())
    } else if entry.contains("://") {
        Err("Leave out the scheme: type a host or host:port.".to_string())
    } else if entry.chars().any(char::is_whitespace) {
        Err("An entry cannot contain spaces.".to_string())
    } else {
        Ok(())
    }
}

/// A string value redacted in [`fmt::Debug`] output so sensitive buffers never appear in logs.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct HiddenString(String);

impl HiddenString {
    #[must_use]
    pub fn new(value: String) -> Self {
        Self(value)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn as_mut_string(&mut self) -> &mut String {
        &mut self.0
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[must_use]
    pub fn char_count(&self) -> usize {
        self.0.chars().count()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    #[must_use]
    pub fn take(&mut self) -> String {
        std::mem::take(&mut self.0)
    }
}

impl fmt::Debug for HiddenString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// In-progress masked API key entry for a specific provider.
#[derive(Debug, Clone)]
pub struct ApiKeyEntry {
    pub provider: LlmProviderKind,
    value: HiddenString,
}

impl ApiKeyEntry {
    #[must_use]
    pub fn new(provider: LlmProviderKind) -> Self {
        Self {
            provider,
            value: HiddenString::default(),
        }
    }

    /// Returns a masked dot string representing the entered key length.
    #[must_use]
    pub fn masked(&self) -> String {
        let count = self.value.char_count();
        "•".repeat(count.min(48))
    }

    #[must_use]
    pub fn char_count(&self) -> usize {
        self.value.char_count()
    }

    pub fn edit(&mut self, f: impl FnOnce(&mut String)) {
        f(self.value.as_mut_string());
    }

    #[must_use]
    pub fn into_secret(mut self) -> String {
        self.value.take()
    }
}

/// The open "Add account" form of Claude Code or Codex.
#[derive(Debug, Clone, Default)]
pub struct AccountForm {
    pub backend: Option<BackendKind>,
    pub name: String,
    /// Empty uses the suggested folder.
    pub folder: String,
}

/// Calendar-aligned 7-row (Mon–Sun) × N-week (at least 13) token activity grid.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeatmapGrid {
    pub weeks: Vec<[Option<DailyActivityBucket>; 7]>,
}

impl HeatmapGrid {
    /// Organizes `buckets` into Mon–Sun rows by each day's real calendar weekday,
    /// leaving empty cells before the first day and after the last day and ensuring
    /// at least [`MIN_HEATMAP_WEEKS`] columns.
    #[must_use]
    pub fn from_buckets(buckets: &[DailyActivityBucket]) -> Self {
        let mut parsed: Vec<(i64, DailyActivityBucket)> = Vec::with_capacity(buckets.len());
        for bucket in buckets {
            if let Some(day_num) = iso_date_to_days(&bucket.day) {
                let mut clamped = bucket.clone();
                clamped.intensity = clamped.intensity.min(4);
                parsed.push((day_num, clamped));
            }
        }
        if parsed.is_empty() {
            return Self {
                weeks: vec![[None, None, None, None, None, None, None]; MIN_HEATMAP_WEEKS],
            };
        }

        let min_day = parsed.iter().map(|(d, _)| *d).min().unwrap_or(0);
        let max_day = parsed.iter().map(|(d, _)| *d).max().unwrap_or(min_day);
        let start_weekday = days_to_weekday(min_day) as i64;
        let end_weekday = days_to_weekday(max_day) as i64;
        let start_monday = min_day - start_weekday;
        let end_sunday = max_day + (6 - end_weekday);
        let active_weeks = (((end_sunday - start_monday) / 7) + 1).max(1) as usize;
        let lead_pad = MIN_HEATMAP_WEEKS.saturating_sub(active_weeks);
        let total_weeks = lead_pad + active_weeks;

        let mut weeks: Vec<[Option<DailyActivityBucket>; 7]> =
            vec![[None, None, None, None, None, None, None]; total_weeks];

        for (day_num, bucket) in parsed {
            let week_idx = lead_pad + ((day_num - start_monday) / 7) as usize;
            let row_idx = days_to_weekday(day_num);
            if let Some(week) = weeks.get_mut(week_idx) {
                week[row_idx] = Some(bucket);
            }
        }

        Self { weeks }
    }
}

/// Computes `0 = Mon .. 6 = Sun` for an ISO `YYYY-MM-DD` date, returning `None` for invalid dates.
#[must_use]
pub fn weekday_from_iso(day: &str) -> Option<usize> {
    iso_date_to_days(day).map(days_to_weekday)
}

#[inline]
fn days_to_weekday(days_since_unix_epoch: i64) -> usize {
    // 1970-01-01 was Thursday (3 when Mon = 0).
    (days_since_unix_epoch + 3).rem_euclid(7) as usize
}

/// Converts `YYYY-MM-DD` to days since 1970-01-01 (Howard Hinnant's civil calendar algorithm).
fn iso_date_to_days(iso: &str) -> Option<i64> {
    let mut parts = iso.split('-');
    let year_s = parts.next()?;
    let month_s = parts.next()?;
    let day_s = parts.next()?;
    if parts.next().is_some() || year_s.len() != 4 || month_s.len() != 2 || day_s.len() != 2 {
        return None;
    }
    let year: i64 = year_s.parse().ok()?;
    let month: u32 = month_s.parse().ok()?;
    let day: u32 = day_s.parse().ok()?;
    if year <= 0 || !(1..=12).contains(&month) || day == 0 {
        return None;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let max_day = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if day > max_day {
        return None;
    }
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe as i64 - 719_468)
}

/// Formats a sanitized hover tooltip string for one heatmap bucket.
#[must_use]
pub fn tooltip_for_bucket(bucket: &DailyActivityBucket) -> String {
    let backend = bucket
        .top_backend
        .as_deref()
        .map(sanitize_single_line)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "none".to_string());
    format!(
        "{} · {} tokens · {} turns · {} sessions · top: {}",
        sanitize_single_line(&bucket.day),
        format_compact_number(bucket.total_tokens),
        bucket.turn_count,
        bucket.session_count,
        backend
    )
}

/// Whether a skill with `scope` may be edited in the Skills Hub (only global skills).
#[must_use]
pub const fn can_edit_skill(scope: ExtensionScope) -> bool {
    matches!(scope, ExtensionScope::Global)
}

/// Result of live `SKILL.md` frontmatter validation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillValidation {
    pub valid: bool,
    pub parsed_name: Option<String>,
    pub parsed_description: Option<String>,
    pub errors: Vec<String>,
}

/// Validates a global skill identifier (`[a-z0-9_-]{1,64}`, rejecting Windows reserved devices).
pub fn validate_skill_name(name: &str) -> Result<(), String> {
    let is_plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_';
    if name.is_empty() || name.len() > MAX_SKILL_NAME_CHARS || !name.chars().all(is_plain) {
        return Err(format!(
            "Skill name must be 1 to {MAX_SKILL_NAME_CHARS} characters from a-z, 0-9, '-', and '_'."
        ));
    }
    if is_windows_device_name(name) {
        return Err("This skill name is reserved on Windows.".to_string());
    }
    Ok(())
}

fn is_windows_device_name(name: &str) -> bool {
    matches!(name, "con" | "prn" | "aux" | "nul")
        || ["com", "lpt"].iter().any(|dev| {
            name.strip_prefix(dev)
                .is_some_and(|port| port.len() == 1 && port.bytes().all(|b| b.is_ascii_digit()))
        })
}

/// Validates `SKILL.md` content using the same rules as `zeal-core::instructions::save_global_skill`.
#[must_use]
pub fn validate_skill_markdown(expected_name: Option<&str>, content: &str) -> SkillValidation {
    let mut errors = Vec::new();
    if let Some(name) = expected_name
        && let Err(err) = validate_skill_name(name)
    {
        errors.push(err);
    }
    if content.len() > MAX_SKILL_BYTES {
        errors.push(format!(
            "SKILL.md exceeds {} KiB limit.",
            MAX_SKILL_BYTES / 1024
        ));
    }

    let (parsed_name, parsed_description) = match parse_skill_frontmatter(content) {
        Some((name, desc)) => {
            if let Err(err) = validate_skill_name(&name) {
                errors.push(err);
            }
            if let Some(expected) = expected_name
                && name != expected
            {
                errors.push(format!("Frontmatter name must match '{expected}'."));
            }
            let single = desc.split_whitespace().collect::<Vec<_>>().join(" ");
            if single.is_empty()
                || single.chars().count() > MAX_SKILL_DESC_CHARS
                || single.chars().any(char::is_control)
            {
                errors.push(format!(
                    "Description must be 1 to {MAX_SKILL_DESC_CHARS} single-line characters."
                ));
            }
            (Some(name), Some(single))
        }
        None => {
            errors.push(
                "Must start with YAML frontmatter (---) containing 'name:' and 'description:'."
                    .to_string(),
            );
            (None, None)
        }
    };

    SkillValidation {
        valid: errors.is_empty(),
        parsed_name,
        parsed_description,
        errors,
    }
}

fn parse_skill_frontmatter(raw: &str) -> Option<(String, String)> {
    let normalized = raw.replace("\r\n", "\n");
    let rest = normalized.strip_prefix("---\n")?;
    let end_idx = rest.find("\n---")?;
    let frontmatter = &rest[..end_idx];

    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut lines = frontmatter.lines().peekable();

    while let Some(line) = lines.next() {
        if let Some(val) = line.strip_prefix("name:") {
            let cleaned = unquote_yaml(val.trim());
            if !cleaned.is_empty() {
                name = Some(cleaned);
            }
        } else if let Some(val) = line.strip_prefix("description:") {
            let trimmed = val.trim();
            if matches!(trimmed, ">" | ">-" | "|" | "|-") {
                let mut parts = Vec::new();
                while let Some(next_line) = lines.peek() {
                    if next_line.starts_with(' ') || next_line.starts_with('\t') {
                        parts.push(next_line.trim().to_string());
                        lines.next();
                    } else {
                        break;
                    }
                }
                let joined = if trimmed.starts_with('|') {
                    parts.join("\n")
                } else {
                    parts.join(" ")
                };
                if !joined.trim().is_empty() {
                    description = Some(joined.trim().to_string());
                }
            } else {
                let cleaned = unquote_yaml(trimmed);
                if !cleaned.is_empty() {
                    description = Some(cleaned);
                }
            }
        }
    }

    match (name, description) {
        (Some(n), Some(d)) => Some((n, d)),
        _ => None,
    }
}

fn unquote_yaml(s: &str) -> String {
    let inner = |quote: char| s.strip_prefix(quote)?.strip_suffix(quote);
    if let Some(inner) = inner('"') {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.trim().chars().peekable();
        while let Some(c) = chars.next() {
            match chars.peek() {
                Some(&escaped @ ('"' | '\\')) if c == '\\' => {
                    out.push(escaped);
                    chars.next();
                }
                _ => out.push(c),
            }
        }
        out
    } else if let Some(inner) = inner('\'') {
        inner.trim().replace("''", "'")
    } else {
        s.to_string()
    }
}

/// Form state for creating a new global `SKILL.md`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewSkillForm {
    pub name: String,
    pub description: String,
    pub body: String,
}

impl NewSkillForm {
    /// Returns `true` when the user has typed any text into the form.
    #[must_use]
    pub fn has_input(&self) -> bool {
        !self.name.trim().is_empty()
            || !self.description.trim().is_empty()
            || !self.body.trim().is_empty()
    }

    /// Generates the full `SKILL.md` document for this form.
    #[must_use]
    pub fn render_markdown(&self) -> String {
        let name = self.name.trim();
        let desc = self
            .description
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let body = if self.body.trim().is_empty() {
            "Describe when and how the agent should apply this skill."
        } else {
            self.body.trim()
        };
        let needs_quotes = desc.contains([':', '#']) || !desc.starts_with(char::is_alphanumeric);
        let formatted_desc = if needs_quotes {
            format!("\"{}\"", desc.replace('\\', "\\\\").replace('"', "\\\""))
        } else {
            desc
        };
        format!("---\nname: {name}\ndescription: {formatted_desc}\n---\n\n{body}\n")
    }

    /// Runs live validation on the form fields and generated `SKILL.md`.
    #[must_use]
    pub fn validate(&self) -> SkillValidation {
        let name = self.name.trim();
        if self.description.trim().is_empty() {
            let mut errors: Vec<String> = validate_skill_name(name).err().into_iter().collect();
            errors.push("Add a description that says when to use the skill.".to_string());
            return SkillValidation {
                errors,
                ..SkillValidation::default()
            };
        }
        let md = self.render_markdown();
        validate_skill_markdown(Some(name), &md)
    }

    /// Builds [`ClientCommand::SaveSkill`] when valid, or returns validation errors.
    pub fn build_save_command(&self) -> Result<ClientCommand, Vec<String>> {
        let check = self.validate();
        if !check.valid {
            return Err(check.errors);
        }
        Ok(ClientCommand::SaveSkill {
            name: self.name.trim().to_string(),
            content: SecretText::new(self.render_markdown()),
            expected_sha256: None,
        })
    }

    pub fn clear(&mut self) {
        self.name.clear();
        self.description.clear();
        self.body.clear();
    }
}

/// Formats usage rows as RFC 4180 CSV with spreadsheet formula-injection neutralization
/// (`=`, `+`, `-`, `@`, `\t`, `\r` leading characters are prefixed with `'`).
#[must_use]
pub fn export_usage_csv(rows: &[UsageRow]) -> String {
    let mut out = String::from(
        "backend,provider,model,turns,incomplete_turns,has_gaps,input_tokens,cached_tokens,output_tokens,cost_usd\n",
    );
    for row in rows {
        let provider = row.provider.as_deref().unwrap_or("");
        let model = row.model.as_deref().unwrap_or("");
        let input = row.input_tokens.map_or(String::new(), |v| v.to_string());
        let cached = row.cached_tokens.map_or(String::new(), |v| v.to_string());
        let output = row.output_tokens.map_or(String::new(), |v| v.to_string());
        let cost = row.cost_micros.map_or(String::new(), |m| {
            format!("{}.{:02}", m / 1_000_000, m % 1_000_000 / 10_000)
        });

        let fields = [
            csv_escape_field(row.backend.as_str()),
            csv_escape_field(provider),
            csv_escape_field(model),
            row.turns.to_string(),
            row.incomplete_turns.to_string(),
            row.has_gaps.to_string(),
            input,
            cached,
            output,
            cost,
        ];
        out.push_str(&fields.join(","));
        out.push('\n');
    }
    out
}

fn csv_escape_field(raw: &str) -> String {
    let formula_prefix = raw.starts_with(['=', '+', '-', '@', '\t', '\r'])
        || raw.trim_start().starts_with(['=', '+', '-', '@']);
    let value = if formula_prefix {
        format!("'{raw}")
    } else {
        raw.to_string()
    };
    let needs_quotes = formula_prefix || value.contains([',', '"', '\n', '\r']);
    if needs_quotes {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value
    }
}

/// Serializes usage rows as pretty-printed JSON using `serde_json`.
#[must_use]
pub fn export_usage_json(rows: &[UsageRow]) -> String {
    serde_json::to_string_pretty(rows).unwrap_or_else(|_| "[]".to_string())
}

/// Next value of a `-` or `+` button, or `None` at the end of the range. A value of the user
/// beyond the range stays, unless the button moves towards the range.
#[must_use]
pub fn step_value(
    current: impl TryInto<u64>,
    delta: i64,
    range: std::ops::RangeInclusive<u64>,
) -> Option<u64> {
    let current = current.try_into().ok()?;
    let next = current.saturating_add_signed(delta);
    if delta < 0 {
        Some(next.max(*range.start())).filter(|next| *next < current)
    } else {
        Some(next.min(*range.end())).filter(|next| *next > current)
    }
}

/// Days to ask for in `GetUsage`, which has no value for all time.
#[must_use]
pub const fn usage_query_days(days: u32) -> u32 {
    if days == 0 { MAX_USAGE_DAYS } else { days }
}

/// Error returned when a targeted TOML control cannot safely update `config.toml`
/// without risking formatting or semantic corruption.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TomlEditError {
    UnsafeToEdit(String),
}

impl fmt::Display for TomlEditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsafeToEdit(msg) => f.write_str(msg),
        }
    }
}

/// Updates or inserts `key = value_literal` under `[table]` while preserving user
/// comments, section/key ordering, unknown keys, and CRLF/LF line endings.
///
/// Refuses safely (pointing to the raw `config.toml` editor) if the file contains
/// syntax errors, inline tables or dotted keys defining `table`, duplicate headers,
/// multi-line values for `key`, or if post-edit TOML verification detects any unexpected change.
pub fn set_toml_value(
    raw: &str,
    table: &str,
    key: &str,
    value_literal: &str,
) -> Result<String, TomlEditError> {
    // The line scan splits at the first `=`.
    if key.contains('=') {
        return Err(TomlEditError::UnsafeToEdit(format!(
            "A name with '=' cannot be saved here; edit [{table}] in the raw config.toml editor."
        )));
    }
    let before = parse_toml_table(raw)?;
    let parsed_value = parse_value_literal(value_literal)?;
    let nl = if raw.contains("\r\n") { "\r\n" } else { "\n" };

    let mut lines = split_lines_preserving_endings(raw);
    let scan = scan_toml_lines(&lines, table, key)?;

    if let Some(target_idx) = scan.key_line {
        let (content, ending) = &lines[target_idx];
        let (lhs, rhs) = content.split_once('=').ok_or_else(|| {
            TomlEditError::UnsafeToEdit(
                "Could not parse key assignment; edit in the raw config.toml editor.".to_string(),
            )
        })?;
        let (_, trailing_comment) = split_value_and_comment(rhs)?;
        let eq_space = if lhs.ends_with(' ') || lhs.ends_with('\t') {
            ""
        } else {
            " "
        };
        let new_line = format!("{lhs}{eq_space}= {value_literal}{trailing_comment}");
        let ending_owned = ending.clone();
        lines[target_idx] = (new_line, ending_owned);
    } else if let Some(insert_idx) = scan.table_insert_idx {
        // Ensure the preceding line ends with a newline before inserting.
        if insert_idx > 0 && lines[insert_idx - 1].1.is_empty() {
            lines[insert_idx - 1].1 = nl.to_string();
        }
        lines.insert(
            insert_idx,
            (format!("{key} = {value_literal}"), nl.to_string()),
        );
    } else {
        // Missing table: append a new `[table]` section at the end.
        if !lines.is_empty() {
            if let Some(last) = lines.last_mut()
                && last.1.is_empty()
            {
                last.1 = nl.to_string();
            }
            if lines.last().is_some_and(|(txt, _)| !txt.trim().is_empty()) {
                lines.push((String::new(), nl.to_string()));
            }
        }
        lines.push((format!("[{table}]"), nl.to_string()));
        lines.push((format!("{key} = {value_literal}"), nl.to_string()));
    }

    let output = join_lines(&lines);
    verify_single_key_change(&before, &output, table, key, Some(parsed_value))?;
    Ok(output)
}

/// Removes `key` under `[table]` if present while preserving comments, order, and line endings.
pub fn remove_toml_key(raw: &str, table: &str, key: &str) -> Result<String, TomlEditError> {
    let before = parse_toml_table(raw)?;
    let mut lines = split_lines_preserving_endings(raw);
    let scan = scan_toml_lines(&lines, table, key)?;
    let Some(target_idx) = scan.key_line else {
        // A key that is written another way must not pass as removed.
        let name = key_name(key);
        let present = table
            .split('.')
            .try_fold(&before, |t, segment| t.get(segment)?.as_table())
            .is_some_and(|t| t.contains_key(&name));
        if present {
            return Err(TomlEditError::UnsafeToEdit(format!(
                "[{table}] is written in another form; edit it in the raw config.toml editor."
            )));
        }
        return Ok(raw.to_string());
    };
    let (content, _) = &lines[target_idx];
    if let Some((_, rhs)) = content.split_once('=') {
        let _ = split_value_and_comment(rhs)?;
    }
    lines.remove(target_idx);
    let output = join_lines(&lines);
    verify_single_key_change(&before, &output, table, key, None)?;
    Ok(output)
}

/// The name that a key means. A quoted key, such as a path, is decoded.
fn key_name(key: &str) -> String {
    toml::from_str::<toml::Table>(&format!("{key} = 0"))
        .ok()
        .and_then(|table| table.into_iter().next())
        .map_or_else(|| key.to_string(), |(name, _)| name)
}

fn parse_toml_table(raw: &str) -> Result<toml::Table, TomlEditError> {
    toml::from_str::<toml::Table>(raw).map_err(|_| {
        TomlEditError::UnsafeToEdit(
            "config.toml has syntax errors; edit it in the raw config.toml editor.".to_string(),
        )
    })
}

fn parse_value_literal(value_literal: &str) -> Result<toml::Value, TomlEditError> {
    let probe = format!("v = {value_literal}");
    let mut tbl = toml::from_str::<toml::Table>(&probe).map_err(|_| {
        TomlEditError::UnsafeToEdit(
            "Invalid TOML value literal; edit in the raw config.toml editor.".to_string(),
        )
    })?;
    tbl.remove("v").ok_or_else(|| {
        TomlEditError::UnsafeToEdit(
            "Invalid TOML value literal; edit in the raw config.toml editor.".to_string(),
        )
    })
}

fn split_lines_preserving_endings(raw: &str) -> Vec<(String, String)> {
    if raw.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start = 0;
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            if i > start && bytes[i - 1] == b'\r' {
                out.push((raw[start..i - 1].to_string(), "\r\n".to_string()));
            } else {
                out.push((raw[start..i].to_string(), "\n".to_string()));
            }
            start = i + 1;
        }
        i += 1;
    }
    if start < raw.len() {
        out.push((raw[start..].to_string(), String::new()));
    }
    out
}

fn join_lines(lines: &[(String, String)]) -> String {
    let mut out = String::new();
    for (content, ending) in lines {
        out.push_str(content);
        out.push_str(ending);
    }
    out
}

struct TomlScan {
    key_line: Option<usize>,
    table_insert_idx: Option<usize>,
}

fn scan_toml_lines(
    lines: &[(String, String)],
    target_table: &str,
    target_key: &str,
) -> Result<TomlScan, TomlEditError> {
    let mut current_table = String::new();
    let mut table_header_count = 0usize;
    let mut in_target_table = false;
    let mut table_last_content_idx: Option<usize> = None;
    let mut key_line: Option<usize> = None;
    let mut multiline_delim: Option<&'static str> = None;
    let mut bracket_depth: i32 = 0;
    let mut brace_depth: i32 = 0;

    let target_segments: Vec<&str> = target_table.split('.').collect();
    let top_segment = target_segments[0];

    for (idx, (line, _)) in lines.iter().enumerate() {
        if let Some(delim) = multiline_delim {
            if line.contains(delim) {
                multiline_delim = None;
            }
            continue;
        }
        if bracket_depth > 0 || brace_depth > 0 {
            let (bd, cd, md) = update_nesting(line, bracket_depth, brace_depth)?;
            bracket_depth = bd;
            brace_depth = cd;
            multiline_delim = md;
            continue;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        // Table or array-of-tables header.
        if trimmed.starts_with('[') {
            let is_array = trimmed.starts_with("[[");
            let header_raw = strip_header_comment(trimmed);
            let name = if is_array {
                header_raw
                    .strip_prefix("[[")
                    .and_then(|s| s.strip_suffix("]]"))
            } else {
                header_raw
                    .strip_prefix('[')
                    .and_then(|s| s.strip_suffix(']'))
            };
            let Some(name) = name else {
                return Err(TomlEditError::UnsafeToEdit(
                    "Complex TOML table header; edit in the raw config.toml editor.".to_string(),
                ));
            };
            let normalized = normalize_table_header(name);
            if is_array && (normalized == target_table || normalized == top_segment) {
                return Err(TomlEditError::UnsafeToEdit(
                    "Target table is an array of tables; edit in the raw config.toml editor."
                        .to_string(),
                ));
            }
            current_table = normalized;
            if current_table == target_table {
                table_header_count += 1;
                if table_header_count > 1 {
                    return Err(TomlEditError::UnsafeToEdit(
                        "Duplicate table header; edit in the raw config.toml editor.".to_string(),
                    ));
                }
                in_target_table = true;
                table_last_content_idx = Some(idx);
            } else {
                in_target_table = false;
            }
            continue;
        }

        // Key-value assignment line.
        let Some((lhs, rhs)) = line.split_once('=') else {
            return Err(TomlEditError::UnsafeToEdit(
                "Unrecognized TOML line; edit in the raw config.toml editor.".to_string(),
            ));
        };
        let lhs_trimmed = lhs.trim();

        // Check for inline table or dotted key conflicting with `target_table` / `target_key`.
        if current_table.is_empty() {
            if lhs_trimmed == target_table || lhs_trimmed == top_segment {
                return Err(TomlEditError::UnsafeToEdit(format!(
                    "[{target_table}] is defined as an inline table; edit it in the raw config.toml editor."
                )));
            }
            if lhs_trimmed.starts_with(&format!("{target_table}."))
                || lhs_trimmed.starts_with(&format!("{top_segment}."))
            {
                return Err(TomlEditError::UnsafeToEdit(format!(
                    "[{target_table}] uses dotted keys; edit it in the raw config.toml editor."
                )));
            }
        } else if !in_target_table && target_table.starts_with(&format!("{current_table}.")) {
            let rel = &target_table[current_table.len() + 1..];
            if lhs_trimmed == rel || lhs_trimmed.starts_with(&format!("{rel}.")) {
                return Err(TomlEditError::UnsafeToEdit(format!(
                    "[{target_table}] uses inline or dotted keys; edit it in the raw config.toml editor."
                )));
            }
        }

        // Track multi-line values on the RHS.
        let (bd, cd, md) = update_nesting(rhs, 0, 0)?;

        if in_target_table {
            table_last_content_idx = Some(idx);
            if lhs_trimmed == target_key {
                if bd > 0 || cd > 0 || md.is_some() {
                    return Err(TomlEditError::UnsafeToEdit(format!(
                        "'{target_key}' spans multiple lines; edit it in the raw config.toml editor."
                    )));
                }
                if key_line.is_some() {
                    return Err(TomlEditError::UnsafeToEdit(format!(
                        "Duplicate key '{target_key}'; edit in the raw config.toml editor."
                    )));
                }
                key_line = Some(idx);
            } else if lhs_trimmed.starts_with(&format!("{target_key}.")) {
                return Err(TomlEditError::UnsafeToEdit(format!(
                    "'{target_key}' uses dotted subkeys; edit it in the raw config.toml editor."
                )));
            }
        }

        bracket_depth = bd;
        brace_depth = cd;
        multiline_delim = md;
    }

    Ok(TomlScan {
        key_line,
        table_insert_idx: table_last_content_idx.map(|i| i + 1),
    })
}

fn strip_header_comment(trimmed: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in trimmed.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '#' if !in_double && !in_single => return trimmed[..idx].trim_end(),
            _ => {}
        }
    }
    trimmed
}

fn normalize_table_header(raw: &str) -> String {
    raw.split('.').map(str::trim).collect::<Vec<_>>().join(".")
}

/// Splits the RHS of `key = rhs` into `(value_part, trailing_comment_with_leading_space)`,
/// refusing multi-line strings or unclosed brackets/braces.
fn split_value_and_comment(rhs: &str) -> Result<(&str, &str), TomlEditError> {
    let trimmed = rhs.trim_start();
    if trimmed.starts_with("\"\"\"") || trimmed.starts_with("'''") {
        return Err(TomlEditError::UnsafeToEdit(
            "Multi-line string value; edit in the raw config.toml editor.".to_string(),
        ));
    }

    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    let mut brackets = 0i32;
    let mut braces = 0i32;
    let mut comment_pos: Option<usize> = None;

    for (idx, ch) in rhs.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '[' if !in_double && !in_single => brackets += 1,
            ']' if !in_double && !in_single => brackets -= 1,
            '{' if !in_double && !in_single => braces += 1,
            '}' if !in_double && !in_single => braces -= 1,
            '#' if !in_double && !in_single => {
                comment_pos = Some(idx);
                break;
            }
            _ => {}
        }
    }

    if in_double || in_single || brackets != 0 || braces != 0 {
        return Err(TomlEditError::UnsafeToEdit(
            "Value spans multiple lines; edit in the raw config.toml editor.".to_string(),
        ));
    }

    if let Some(hash_idx) = comment_pos {
        let before_hash = &rhs[..hash_idx];
        let trimmed_end = before_hash.trim_end_matches([' ', '\t']);
        Ok((trimmed_end, &rhs[trimmed_end.len()..]))
    } else {
        Ok((rhs.trim_end(), ""))
    }
}

fn update_nesting(
    s: &str,
    mut brackets: i32,
    mut braces: i32,
) -> Result<(i32, i32, Option<&'static str>), TomlEditError> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    let mut multiline: Option<&'static str> = None;

    while i < bytes.len() {
        if let Some(delim) = multiline {
            if bytes[i..].starts_with(delim.as_bytes()) {
                multiline = None;
                i += 3;
                continue;
            }
            i += 1;
            continue;
        }
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if !in_double && !in_single {
            if bytes[i..].starts_with(b"\"\"\"") {
                multiline = Some("\"\"\"");
                i += 3;
                continue;
            }
            if bytes[i..].starts_with(b"'''") {
                multiline = Some("'''");
                i += 3;
                continue;
            }
        }
        match bytes[i] {
            b'\\' if in_double => escaped = true,
            b'"' if !in_single => in_double = !in_double,
            b'\'' if !in_double => in_single = !in_single,
            b'[' if !in_double && !in_single => brackets += 1,
            b']' if !in_double && !in_single => brackets = (brackets - 1).max(0),
            b'{' if !in_double && !in_single => braces += 1,
            b'}' if !in_double && !in_single => braces = (braces - 1).max(0),
            b'#' if !in_double && !in_single => break,
            _ => {}
        }
        i += 1;
    }
    Ok((brackets, braces, multiline))
}

fn verify_single_key_change(
    before: &toml::Table,
    after_raw: &str,
    table_path: &str,
    key: &str,
    new_val: Option<toml::Value>,
) -> Result<(), TomlEditError> {
    let after = toml::from_str::<toml::Table>(after_raw).map_err(|_| {
        TomlEditError::UnsafeToEdit(
            "Edited TOML could not be validated; edit in the raw config.toml editor.".to_string(),
        )
    })?;
    let mut expected = before.clone();
    let mut cursor = &mut expected;
    for segment in table_path.split('.') {
        let entry = cursor
            .entry(segment.to_string())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        let Some(sub) = entry.as_table_mut() else {
            return Err(TomlEditError::UnsafeToEdit(
                "Target table conflicts with non-table key; edit in the raw config.toml editor."
                    .to_string(),
            ));
        };
        cursor = sub;
    }
    let name = key_name(key);
    match new_val {
        Some(v) => {
            cursor.insert(name, v);
        }
        None => {
            cursor.remove(&name);
        }
    }
    if expected != after {
        return Err(TomlEditError::UnsafeToEdit(
            "Safe edit check did not match; edit in the raw config.toml editor.".to_string(),
        ));
    }
    Ok(())
}

/// Saved view fields swapped temporarily while fading out the closing Settings surface.
#[derive(Debug)]
pub struct SettingsExitPreviewBackup {
    raw_editor_open: bool,
    raw_editor_dirty: bool,
    raw_editor_text: HiddenString,
    feedback_message: Option<String>,
    feedback_is_error: bool,
}

/// Complete pure UI state for the GPUI Settings overlay, Profile Heatmap, and Skills Hub.
#[derive(Debug)]
pub struct SettingsViewState {
    pub open: bool,
    pub section: SettingsSection,
    pub focus: SettingsFocus,
    /// Live filter query in the Settings navigation rail search box.
    pub section_search: String,
    pub search_index: usize,
    /// Cursor of the multi-line editor with the focus.
    pub cursor: TextCursor,

    // Profile & Activity
    pub profile_days: u32,
    pub profile_stats: Option<ProfileStats>,
    pub selected_day: Option<String>,
    pub profile_show_by_model: bool,

    // Usage
    pub usage_days: u32,
    pub usage_rows: Vec<UsageRow>,

    // Config & Raw TOML Editor
    pub config_loaded: bool,
    pub config_toml: SecretText,
    pub config_sha256: String,
    pub parsed_config: ZealConfig,
    pub provider_keys: Vec<ProviderKeyStatus>,
    pub restart_required: Vec<String>,
    /// Why the text of the settings file is not in effect.
    pub config_problem: Option<String>,
    pub raw_editor_open: bool,
    raw_editor_text: HiddenString,
    pub raw_editor_base_sha256: String,
    pub raw_editor_dirty: bool,
    pub raw_editor_outdated: bool,
    /// Text of the raw editor that is being saved.
    raw_editor_sent: Option<HiddenString>,
    pub accent_input: String,
    pub default_model_input: String,
    /// The host that is being typed for the network allowlist.
    pub host_input: String,
    /// The entry that was sent to be saved. The field keeps it until the file holds it.
    pub(crate) host_sent: Option<String>,
    pub sandbox_support: Option<SandboxSupport>,

    // Masked API key entry
    pub api_key_entry: Option<ApiKeyEntry>,
    pub account_form: AccountForm,

    // Skills Hub, Plugins, MCP
    pub skills: Vec<SkillInfo>,
    pub plugins: Vec<PluginInfo>,
    pub mcp_servers: Vec<McpServerInfo>,
    // GitHub Review & PR accounts (non-secret summaries + transient masked token drafts)
    pub github_accounts: Vec<GitHubAccountSummary>,
    pub github_error: Option<String>,
    pub github_saving: bool,
    pub github_account_id_draft: String,
    pub github_read_token_draft: HiddenString,
    pub github_write_token_draft: HiddenString,
    pub github_repo_draft: String,
    pub selected_skill_name: Option<String>,
    pub selected_skill_scope: Option<ExtensionScope>,
    pub selected_skill_path: Option<String>,
    pub skill_editor_text: String,
    pub skill_editor_original: String,
    pub skill_editor_dirty: bool,
    /// Hash of the original text, so that the daemon can refuse a lost update.
    skill_editor_sha256: String,
    pub new_skill_open: bool,
    pub new_skill_form: NewSkillForm,

    // Permissions Audit Log
    pub audit_log: Vec<AuditLogEntry>,
    pub audit_filter: String,

    // Extension list searches & progressive disclosure state
    pub skills_search: String,
    pub plugins_search: String,
    pub mcp_search: String,
    pub hooks_search: String,
    pub github_search: String,
    pub expanded_details: std::collections::HashSet<String>,

    // Context & Memory
    pub memories: Vec<MemoryEntry>,
    pub memory_filter: String,

    // Terminal
    /// Trusted interactive shells detected on this machine and the platform default label.
    pub terminal_info: Option<(Vec<DetectedShell>, String)>,

    // Browser
    /// Detected browsers and the profile size of the workspace; `None` until the reply.
    pub browser_info: Option<(Vec<DetectedBrowser>, Option<u64>)>,
    pub allowed_origin_input: String,
    pub blocked_origin_input: String,
    /// The entry that is being saved; its field empties when the file holds it.
    origin_sent: Option<(OriginList, String)>,
    /// The address typed for new tabs; `None` shows the saved one.
    new_tab_input: Option<String>,
    /// The address that is being saved.
    new_tab_sent: Option<String>,
    /// "Custom" was clicked for new tabs, so its field is shown.
    new_tab_custom: bool,
    /// The workspace whose profile the next click on "Clear profile" deletes.
    clear_profile_armed: Option<String>,
    /// Workspace of the listed history and its entries; `None` until the reply.
    pub browser_history: Option<(String, Vec<BrowserHistoryEntry>)>,
    /// What the history search field holds.
    pub history_query: String,
    history_armed: Option<(String, HistoryDeletion)>,

    // Data & Storage
    pub disk_usage: Option<DiskUsageReport>,
    pub last_cleanup: Option<(u32, Vec<KeptWorktree>)>,

    // In-flight request flags (always cleared on reply, rejection, or disconnect)
    pub saving_config: bool,
    pub saving_skill: bool,
    pub saving_api_key: bool,
    pub cleaning_worktrees: bool,

    // Stale-reply guards for session/workspace-scoped direct responses
    pending_extensions: usize,
    stale_extensions: usize,
    pending_memories: usize,
    stale_memories: usize,
    pending_storage: usize,
    stale_storage: usize,
    storage_workspace: Option<String>,
    pub git_preferences: Option<GitPreferences>,
    /// Workspace that the Git preferences were last asked for.
    git_workspace: Option<String>,
    expected_skill_name: Option<String>,
    /// Name and text of the skill that is being saved.
    skill_sent: Option<(String, String)>,
    /// The New Skill form as it was sent.
    new_skill_sent: Option<NewSkillForm>,
    /// Cleanups of an earlier workspace that are still under way.
    stale_cleanups: usize,

    // Banner feedback inside Settings
    pub feedback_message: Option<String>,
    pub feedback_is_error: bool,
}

impl Default for SettingsViewState {
    fn default() -> Self {
        Self {
            open: false,
            section: SettingsSection::Profile,
            focus: SettingsFocus::None,
            section_search: String::new(),
            search_index: 0,
            cursor: TextCursor::default(),
            profile_days: 180,
            profile_stats: None,
            selected_day: None,
            profile_show_by_model: false,
            usage_days: 30,
            usage_rows: Vec::new(),
            config_loaded: false,
            config_toml: SecretText::default(),
            config_sha256: String::new(),
            parsed_config: ZealConfig::default(),
            provider_keys: Vec::new(),
            restart_required: Vec::new(),
            config_problem: None,
            raw_editor_open: false,
            raw_editor_text: HiddenString::default(),
            raw_editor_base_sha256: String::new(),
            raw_editor_dirty: false,
            raw_editor_outdated: false,
            raw_editor_sent: None,
            accent_input: String::new(),
            default_model_input: ZealConfig::default().llm.default_model,
            host_input: String::new(),
            host_sent: None,
            sandbox_support: None,
            api_key_entry: None,
            account_form: AccountForm::default(),
            skills: Vec::new(),
            plugins: Vec::new(),
            mcp_servers: Vec::new(),
            github_accounts: Vec::new(),
            github_error: None,
            github_saving: false,
            github_account_id_draft: "primary".to_string(),
            github_read_token_draft: HiddenString::default(),
            github_write_token_draft: HiddenString::default(),
            github_repo_draft: String::new(),
            selected_skill_name: None,
            selected_skill_scope: None,
            selected_skill_path: None,
            skill_editor_text: String::new(),
            skill_editor_original: String::new(),
            skill_editor_dirty: false,
            skill_editor_sha256: String::new(),
            new_skill_open: false,
            new_skill_form: NewSkillForm::default(),
            audit_log: Vec::new(),
            audit_filter: String::new(),
            skills_search: String::new(),
            plugins_search: String::new(),
            mcp_search: String::new(),
            hooks_search: String::new(),
            github_search: String::new(),
            expanded_details: std::collections::HashSet::new(),
            memories: Vec::new(),
            memory_filter: String::new(),
            terminal_info: None,
            browser_info: None,
            allowed_origin_input: String::new(),
            blocked_origin_input: String::new(),
            origin_sent: None,
            new_tab_input: None,
            new_tab_sent: None,
            new_tab_custom: false,
            clear_profile_armed: None,
            browser_history: None,
            history_query: String::new(),
            history_armed: None,
            disk_usage: None,
            last_cleanup: None,
            saving_config: false,
            saving_skill: false,
            saving_api_key: false,
            cleaning_worktrees: false,
            pending_extensions: 0,
            stale_extensions: 0,
            pending_memories: 0,
            stale_memories: 0,
            pending_storage: 0,
            stale_storage: 0,
            storage_workspace: None,
            git_preferences: None,
            git_workspace: None,
            expected_skill_name: None,
            skill_sent: None,
            new_skill_sent: None,
            stale_cleanups: 0,
            feedback_message: None,
            feedback_is_error: false,
        }
    }
}

impl SettingsViewState {
    /// Toggles progressive disclosure state for a settings row keyed by `key`.
    pub fn toggle_detail(&mut self, key: &str) {
        if !self.expanded_details.remove(key) {
            self.expanded_details.insert(key.to_string());
        }
    }

    /// Returns `true` when the progressive disclosure section `key` is expanded.
    #[must_use]
    pub fn is_detail_expanded(&self, key: &str) -> bool {
        self.expanded_details.contains(key)
    }

    pub(crate) fn raw_match(&self) -> bool {
        raw_match_query(&self.section_search)
    }

    /// Returns a mutable reference to the active extension-page filter buffer
    /// for `focus` (Skills, Plugins, MCP, Hooks, or GitHub).
    pub fn extension_search_mut(&mut self, focus: SettingsFocus) -> Option<&mut String> {
        match focus {
            SettingsFocus::SkillsSearch => Some(&mut self.skills_search),
            SettingsFocus::PluginsSearch => Some(&mut self.plugins_search),
            SettingsFocus::McpSearch => Some(&mut self.mcp_search),
            SettingsFocus::HooksSearch => Some(&mut self.hooks_search),
            SettingsFocus::GitHubSearch => Some(&mut self.github_search),
            _ => None,
        }
    }

    /// Clears the active extension-page filter for `focus`, returning `true`
    /// if `focus` targeted one of the five extension pages.
    pub fn clear_extension_search(&mut self, focus: SettingsFocus) -> bool {
        if let Some(search) = self.extension_search_mut(focus) {
            search.clear();
            true
        } else {
            false
        }
    }

    /// Returns the heatmap grid for the loaded [`ProfileStats`], or an empty 13-week grid.
    #[must_use]
    pub fn heatmap_grid(&self) -> HeatmapGrid {
        match &self.profile_stats {
            Some(stats) => HeatmapGrid::from_buckets(&stats.daily_heatmap),
            None => HeatmapGrid::from_buckets(&[]),
        }
    }

    /// Toggles selection of a heatmap day (`YYYY-MM-DD`).
    pub fn select_heatmap_day(&mut self, day: String) {
        if self.selected_day.as_deref() == Some(day.as_str()) {
            self.selected_day = None;
        } else {
            self.selected_day = Some(day);
        }
    }

    /// Returns the bucket for the currently selected heatmap day, if present.
    #[must_use]
    pub fn selected_day_bucket(&self) -> Option<&DailyActivityBucket> {
        let day = self.selected_day.as_deref()?;
        self.profile_stats
            .as_ref()?
            .daily_heatmap
            .iter()
            .find(|b| b.day == day)
    }

    /// Returns `true` when closing Settings would discard unsaved edits.
    #[must_use]
    pub fn has_unsaved_changes(&self) -> bool {
        self.raw_editor_dirty
            || self.skill_editor_dirty
            || (self.new_skill_open && self.new_skill_form.has_input())
    }

    /// Returns `true` when closing the window from Settings would discard
    /// unsaved edits or an in-progress sensitive entry.
    #[must_use]
    pub fn has_unsaved_window_close_state(&self) -> bool {
        self.has_unsaved_changes()
            || self
                .api_key_entry
                .as_ref()
                .is_some_and(|entry| entry.char_count() > 0)
    }

    /// Whether the open page shows skills, plugins or MCP servers.
    #[must_use]
    pub const fn shows_extensions(&self) -> bool {
        self.open
            && matches!(
                self.section,
                SettingsSection::SkillsHub | SettingsSection::Plugins | SettingsSection::McpServers
            )
    }

    /// Clears transient state (including any typed API key) and closes Settings.
    pub fn close_and_discard(&mut self) {
        self.open = false;
        self.focus = SettingsFocus::None;
        self.api_key_entry = None;
        self.account_form = AccountForm::default();
        self.raw_editor_open = false;
        self.raw_editor_text.clear();
        self.raw_editor_dirty = false;
        self.raw_editor_outdated = false;
        self.raw_editor_sent = None;
        self.new_skill_sent = None;
        self.skill_editor_dirty = false;
        self.skill_editor_text = self.skill_editor_original.clone();
        self.new_skill_open = false;
        self.new_skill_form.clear();
        self.allowed_origin_input.clear();
        self.blocked_origin_input.clear();
        self.origin_sent = None;
        self.new_tab_input = None;
        self.new_tab_sent = None;
        self.new_tab_custom = false;
        self.host_input.clear();
        self.host_sent = None;
        self.disarm_deletions();
        self.github_read_token_draft.as_mut_string().clear();
        self.github_write_token_draft.as_mut_string().clear();
        self.github_repo_draft.clear();
        self.github_saving = false;
        self.github_error = None;
        self.feedback_message = None;
        self.feedback_is_error = false;
    }

    /// Resets session-scoped cached lists when switching to a different session.
    pub fn reset_for_session(&mut self, workspace_changed: bool) {
        self.stale_extensions += self.pending_extensions;
        self.pending_extensions = 0;
        self.stale_memories += self.pending_memories;
        self.pending_memories = 0;
        self.skills.clear();
        self.plugins.clear();
        self.mcp_servers.clear();
        self.memories.clear();
        self.browser_history = None;
        self.history_query.clear();
        self.disarm_deletions();
        if workspace_changed {
            self.browser_info = None;
            self.stale_storage += self.pending_storage;
            self.pending_storage = 0;
            self.storage_workspace = None;
            self.git_preferences = None;
            self.git_workspace = None;
            self.disk_usage = None;
            self.last_cleanup = None;
            if std::mem::take(&mut self.cleaning_worktrees) {
                self.stale_cleanups += 1;
            }
            self.expected_skill_name = None;
            if self.selected_skill_scope == Some(ExtensionScope::Project) {
                self.selected_skill_name = None;
                self.selected_skill_scope = None;
                self.selected_skill_path = None;
                self.skill_editor_text.clear();
                self.skill_editor_original.clear();
                self.skill_editor_dirty = false;
            }
        }
    }

    /// Builds the data-fetch commands for entering `section`.
    pub fn commands_for_section(
        &mut self,
        section: SettingsSection,
        session_id: Option<&str>,
        workspace_root: &str,
    ) -> Vec<ClientCommand> {
        self.section = section;
        self.section_search.clear();
        self.search_index = 0;
        self.api_key_entry = None;
        self.account_form = AccountForm::default();
        self.github_read_token_draft.as_mut_string().clear();
        self.github_write_token_draft.as_mut_string().clear();
        self.github_repo_draft.clear();
        self.github_error = None;
        if !self.feedback_is_error && !self.saving_config {
            self.feedback_message = None;
        }
        // Unsaved text of the raw editor stays until it is opened again.
        self.raw_editor_open = false;
        self.focus = SettingsFocus::None;
        self.disarm_deletions();
        // The size may have changed since the section was shown.
        self.browser_info = None;
        self.refresh_commands(session_id, workspace_root)
    }

    /// Builds the data-fetch commands for the open section, which stays as it is.
    pub fn refresh_commands(
        &mut self,
        session_id: Option<&str>,
        workspace_root: &str,
    ) -> Vec<ClientCommand> {
        let mut cmds = Vec::new();
        match self.section {
            SettingsSection::Projects | SettingsSection::ArchivedChats => {
                cmds.push(ClientCommand::ListSessions);
            }
            SettingsSection::Profile => {
                cmds.push(ClientCommand::GetProfileStats {
                    days: self.profile_days,
                });
                if !self.config_loaded {
                    cmds.push(ClientCommand::GetSettings);
                }
            }
            SettingsSection::GitHub => cmds.push(ClientCommand::GetGitHubAccounts),
            SettingsSection::Terminal => {
                cmds.push(ClientCommand::GetSettings);
                cmds.push(ClientCommand::GetTerminalInfo);
            }
            SettingsSection::FilesDiffs
            | SettingsSection::Privacy
            | SettingsSection::About
            | SettingsSection::General
            | SettingsSection::Appearance
            | SettingsSection::Notifications
            | SettingsSection::Hooks
            | SettingsSection::Keybindings => {
                cmds.push(ClientCommand::GetSettings);
            }
            SettingsSection::Models | SettingsSection::Agents => {
                cmds.push(ClientCommand::GetSettings);
                cmds.push(ClientCommand::CheckProviderHealth);
            }
            SettingsSection::SkillsHub | SettingsSection::Plugins | SettingsSection::McpServers => {
                cmds.push(ClientCommand::GetSettings);

                if self.section == SettingsSection::Plugins {
                    cmds.push(ClientCommand::GetGitHubAccounts);
                }
                if let Some(sid) = session_id {
                    self.pending_extensions += 1;
                    cmds.push(ClientCommand::ListExtensions {
                        session_id: sid.to_string(),
                    });
                }
            }
            SettingsSection::Permissions => {
                cmds.push(ClientCommand::GetSettings);
                cmds.push(ClientCommand::GetAuditLog {
                    session_id: None,
                    limit: 100,
                });
            }
            SettingsSection::ContextMemory => {
                cmds.push(ClientCommand::GetSettings);
                if let Some(sid) = session_id {
                    self.pending_memories += 1;
                    cmds.push(ClientCommand::ListMemories {
                        session_id: sid.to_string(),
                        query: if self.memory_filter.trim().is_empty() {
                            None
                        } else {
                            Some(self.memory_filter.trim().to_string())
                        },
                    });
                }
            }
            SettingsSection::History | SettingsSection::BrowserPreview => {
                if self.section == SettingsSection::History && !workspace_root.is_empty() {
                    cmds.push(self.build_history_command(workspace_root));
                }
                cmds.push(ClientCommand::GetSettings);
                cmds.push(ClientCommand::GetBrowserInfo {
                    workspace_root: (!workspace_root.is_empty())
                        .then(|| workspace_root.to_string()),
                });
            }
            SettingsSection::Usage => {
                cmds.push(ClientCommand::GetUsage {
                    session_id: None,
                    days: usage_query_days(self.usage_days),
                });
            }
            SettingsSection::GitWorktrees => {
                // Never `GetSessionPulls`: opening the page must not contact GitHub.
                cmds.push(ClientCommand::GetSettings);
                cmds.extend(self.build_git_preferences_command(workspace_root));
                cmds.push(ClientCommand::GetGitHubAccounts);
            }
            SettingsSection::DataStorage => {
                cmds.push(ClientCommand::GetSettings);
                if !workspace_root.is_empty() {
                    self.pending_storage += 1;
                    self.storage_workspace = Some(workspace_root.to_string());
                    cmds.push(ClientCommand::GetDiskUsage {
                        workspace_root: workspace_root.to_string(),
                    });
                }
            }
        }
        cmds
    }

    /// Asks where worktrees of `workspace_root` go, and for the discovery choices.
    pub fn build_git_preferences_command(&mut self, workspace_root: &str) -> Option<ClientCommand> {
        if workspace_root.is_empty() {
            return None;
        }
        if self.git_workspace.as_deref() != Some(workspace_root) {
            self.git_preferences = None;
        }
        self.git_workspace = Some(workspace_root.to_string());
        Some(ClientCommand::GetGitPreferences {
            workspace_root: workspace_root.to_string(),
        })
    }

    /// Stores an answer, unless it is for a workspace that was left.
    pub fn apply_git_preferences(&mut self, workspace_root: &str, preferences: GitPreferences) {
        if self.git_workspace.as_deref() == Some(workspace_root) {
            self.git_preferences = Some(preferences);
        }
    }

    /// Saves `path` as the folder for new worktrees.
    pub fn build_set_worktree_root_command(&mut self, path: &str) -> Option<ClientCommand> {
        // As a TOML string, so that the backslashes of a Windows path survive.
        let literal = toml::Value::String(path.to_string()).to_string();
        self.build_set_config_value_command("worktrees", "root", &literal)
    }

    /// The `[review.projects]` entry of `workspace_root`, with the path as it is configured.
    #[must_use]
    pub fn project_review(&self, workspace_root: &str) -> Option<(&str, &ReviewDefaults)> {
        let key = normalize_workspace_key(workspace_root.trim());
        self.parsed_config
            .review
            .projects
            .iter()
            .find(|(path, _)| normalize_workspace_key(path) == key)
            .map(|(path, defaults)| (path.as_str(), defaults))
    }

    /// What Review starts with in `workspace_root`: the project's value, then the global one.
    #[must_use]
    pub fn review_defaults(&self, workspace_root: &str) -> (ReviewComparison, Option<String>) {
        let global = &self.parsed_config.review;
        let project = self.project_review(workspace_root).map(|(_, p)| p);
        (
            project
                .and_then(|p| p.comparison)
                .unwrap_or(global.comparison),
            project
                .and_then(|p| p.base.clone())
                .or_else(|| global.base.clone()),
        )
    }

    /// Saves the Review defaults of one project, or removes its entry when both are unset.
    pub fn build_set_project_review_command(
        &mut self,
        workspace_root: &str,
        defaults: &ReviewDefaults,
    ) -> Option<ClientCommand> {
        if workspace_root.trim().is_empty() {
            return None;
        }
        // An entry for the same folder keeps its spelling, so that there is never a second.
        let configured = self.project_review(workspace_root).map(|(path, _)| path);
        let exists = configured.is_some();
        let path = configured.unwrap_or(workspace_root).to_string();
        let key = toml::Value::String(path).to_string();
        let value = toml::Value::try_from(defaults).ok()?;
        if value.as_table().is_some_and(toml::Table::is_empty) {
            if !exists {
                return None;
            }
            return self.build_remove_config_key_command("review.projects", &key);
        }
        self.build_set_config_value_command("review.projects", &key, &value.to_string())
    }

    /// Marks an outgoing `ListExtensions` refresh request.
    pub fn build_refresh_extensions_command(&mut self, session_id: &str) -> ClientCommand {
        self.pending_extensions += 1;
        ClientCommand::ListExtensions {
            session_id: session_id.to_string(),
        }
    }

    /// Marks an outgoing `ListMemories` request.
    pub fn build_list_memories_command(&mut self, session_id: &str) -> ClientCommand {
        self.pending_memories += 1;
        ClientCommand::ListMemories {
            session_id: session_id.to_string(),
            query: if self.memory_filter.trim().is_empty() {
                None
            } else {
                Some(self.memory_filter.trim().to_string())
            },
        }
    }

    /// Marks an outgoing `GetDiskUsage` request.
    pub fn build_disk_usage_command(&mut self, workspace_root: &str) -> ClientCommand {
        self.pending_storage += 1;
        self.storage_workspace = Some(workspace_root.to_string());
        ClientCommand::GetDiskUsage {
            workspace_root: workspace_root.to_string(),
        }
    }

    /// Returns the workspace for which storage data was last requested, if any.
    #[must_use]
    pub fn requested_storage_workspace(&self) -> Option<&str> {
        self.storage_workspace.as_deref()
    }

    /// Requests the raw `SKILL.md` content for `name`, unless that would drop unsaved text.
    pub fn build_get_skill_content_command(
        &mut self,
        name: String,
        workspace_root: Option<String>,
    ) -> Option<ClientCommand> {
        if self.skill_editor_dirty {
            self.show_error("Save or revert your changes to the open skill first.");
            return None;
        }
        self.expected_skill_name = Some(name.clone());
        Some(ClientCommand::GetSkillContent {
            name,
            workspace_root,
        })
    }

    pub(crate) fn show_error(&mut self, message: &str) {
        self.feedback_message = Some(message.to_string());
        self.feedback_is_error = true;
    }

    /// Focuses a multi-line editor with the cursor at the end of `line`.
    pub fn focus_editor(&mut self, focus: SettingsFocus, line: usize) {
        self.focus = focus;
        let text = match focus {
            SettingsFocus::RawToml => self.raw_editor_text.as_str(),
            SettingsFocus::SkillEditor => &self.skill_editor_text,
            SettingsFocus::NewSkillBody => &self.new_skill_form.body,
            _ => return,
        };
        self.cursor = TextCursor::at_line_end(text, line);
    }

    /// Edits the multi-line editor with the focus at its cursor. Returns the line of the
    /// cursor, or `None` if no such editor has the focus.
    pub fn edit_at_cursor(
        &mut self,
        edit: impl FnOnce(&mut TextCursor, &mut String),
    ) -> Option<usize> {
        let mut cursor = self.cursor;
        let line = match self.focus {
            SettingsFocus::RawToml => {
                self.edit_raw_editor(|text| edit(&mut cursor, text));
                cursor.line_and_offset(self.raw_editor_text.as_str()).0
            }
            SettingsFocus::SkillEditor => {
                edit(&mut cursor, &mut self.skill_editor_text);
                self.skill_editor_dirty = self.skill_editor_text != self.skill_editor_original;
                cursor.line_and_offset(&self.skill_editor_text).0
            }
            SettingsFocus::NewSkillBody => {
                edit(&mut cursor, &mut self.new_skill_form.body);
                cursor.line_and_offset(&self.new_skill_form.body).0
            }
            _ => return None,
        };
        self.cursor = cursor;
        Some(line)
    }

    /// Opens the raw `config.toml` editor with the latest text, or with unsaved changes from
    /// before.
    pub fn open_raw_editor(&mut self) {
        self.raw_editor_open = true;
        self.focus = SettingsFocus::RawToml;
        self.cursor = TextCursor::default();
        if self.raw_editor_dirty {
            return;
        }
        self.raw_editor_text = HiddenString::new(self.config_toml.expose().to_string());
        self.raw_editor_base_sha256 = self.config_sha256.clone();
        self.raw_editor_outdated = false;
    }

    /// Reloads the raw `config.toml` editor from the latest server snapshot.
    pub fn reload_raw_editor(&mut self) {
        self.raw_editor_text = HiddenString::new(self.config_toml.expose().to_string());
        self.raw_editor_base_sha256 = self.config_sha256.clone();
        self.raw_editor_dirty = false;
        self.raw_editor_outdated = false;
        self.feedback_message = Some("Reloaded latest config.toml.".to_string());
        self.feedback_is_error = false;
    }

    /// Returns the raw TOML buffer text (never logged).
    #[must_use]
    pub fn raw_editor_text(&self) -> &str {
        self.raw_editor_text.as_str()
    }

    /// Temporarily populates the raw editor view from the last loaded `config.toml`
    /// for an inert closing fade; pass the returned backup to [`Self::restore_exit_preview`].
    pub fn apply_exit_preview(
        &mut self,
        show_raw: bool,
        feedback: Option<(String, bool)>,
    ) -> SettingsExitPreviewBackup {
        let backup = SettingsExitPreviewBackup {
            raw_editor_open: self.raw_editor_open,
            raw_editor_dirty: self.raw_editor_dirty,
            raw_editor_text: std::mem::take(&mut self.raw_editor_text),
            feedback_message: self.feedback_message.take(),
            feedback_is_error: self.feedback_is_error,
        };
        if show_raw {
            self.raw_editor_open = true;
            self.raw_editor_dirty = false;
            self.raw_editor_text = HiddenString::new(self.config_toml.expose().to_string());
        }
        if let Some((msg, is_err)) = feedback {
            self.feedback_message = Some(msg);
            self.feedback_is_error = is_err;
        }
        backup
    }

    /// Restores the state saved by [`Self::apply_exit_preview`].
    pub fn restore_exit_preview(&mut self, backup: SettingsExitPreviewBackup) {
        self.raw_editor_open = backup.raw_editor_open;
        self.raw_editor_dirty = backup.raw_editor_dirty;
        self.raw_editor_text = backup.raw_editor_text;
        self.feedback_message = backup.feedback_message;
        self.feedback_is_error = backup.feedback_is_error;
    }

    /// Applies an edit to the raw TOML editor buffer.
    pub fn edit_raw_editor(&mut self, edit: impl FnOnce(&mut String)) {
        edit(self.raw_editor_text.as_mut_string());
        self.raw_editor_dirty = self.raw_editor_text.as_str() != self.config_toml.expose();
        if !self.raw_editor_dirty {
            self.raw_editor_base_sha256 = self.config_sha256.clone();
            self.raw_editor_outdated = false;
        }
    }

    /// Whether a change can be sent now. Without the current file, a change would replace
    /// all other settings of the user.
    fn can_save_config(&mut self) -> bool {
        if !self.config_loaded {
            self.show_error("The settings are not loaded yet.");
        } else if self.saving_config {
            self.show_error("The last change is still being saved.");
        }
        self.config_loaded && !self.saving_config
    }

    /// Whether a skill can be sent now. The answer to the last one brings the hash that the
    /// next one needs.
    fn can_save_skill(&mut self) -> bool {
        if self.saving_skill {
            self.show_error("The last skill is still being saved.");
        }
        !self.saving_skill
    }

    /// Builds `UpdateSettings` from the raw TOML editor using its opened `expected_sha256`.
    pub fn build_save_raw_editor_command(&mut self) -> Option<ClientCommand> {
        if !self.raw_editor_open || !self.can_save_config() {
            return None;
        }
        self.raw_editor_sent = Some(self.raw_editor_text.clone());
        self.saving_config = true;
        self.feedback_message = Some("Saving config.toml…".to_string());
        self.feedback_is_error = false;
        Some(ClientCommand::UpdateSettings {
            raw_toml: SecretText::new(self.raw_editor_text.as_str().to_string()),
            expected_sha256: (!self.raw_editor_base_sha256.is_empty())
                .then(|| self.raw_editor_base_sha256.clone()),
        })
    }

    /// Applies a single-control edit to `config.toml` via [`set_toml_value`] and builds
    /// `UpdateSettings` with `expected_sha256`, or surfaces an error pointing to the raw editor.
    pub fn build_set_config_value_command(
        &mut self,
        table: &str,
        key: &str,
        value_literal: &str,
    ) -> Option<ClientCommand> {
        self.disarm_deletions();
        if !self.can_save_config() {
            return None;
        }
        match set_toml_value(self.config_toml.expose(), table, key, value_literal) {
            Ok(updated) => {
                self.saving_config = true;
                self.feedback_message = None;
                self.feedback_is_error = false;
                Some(ClientCommand::UpdateSettings {
                    raw_toml: SecretText::new(updated),
                    expected_sha256: (!self.config_sha256.is_empty())
                        .then(|| self.config_sha256.clone()),
                })
            }
            Err(TomlEditError::UnsafeToEdit(msg)) => {
                self.feedback_message = Some(msg);
                self.feedback_is_error = true;
                None
            }
        }
    }

    /// Builds one `UpdateSettings` that removes every `[files]` preference.
    pub fn build_reset_files_command(&mut self) -> Option<ClientCommand> {
        if !self.can_save_config() {
            return None;
        }
        let mut raw = self.config_toml.expose().to_string();
        for key in ["word_wrap", "line_numbers", "tab_width", "expand_diffs"] {
            match remove_toml_key(&raw, "files", key) {
                Ok(updated) => raw = updated,
                Err(TomlEditError::UnsafeToEdit(msg)) => {
                    self.show_error(&msg);
                    return None;
                }
            }
        }
        self.saving_config = true;
        self.feedback_message = None;
        self.feedback_is_error = false;
        Some(ClientCommand::UpdateSettings {
            raw_toml: SecretText::new(raw),
            expected_sha256: (!self.config_sha256.is_empty()).then(|| self.config_sha256.clone()),
        })
    }

    /// Builds `UpdateSettings` that turns one provider on or off for new work.
    pub fn build_set_provider_enabled_command(
        &mut self,
        provider: &ProviderId,
        enabled: bool,
    ) -> Option<ClientCommand> {
        if !self.can_save_config() {
            return None;
        }
        match set_provider_enabled_toml(self.config_toml.expose(), provider, enabled) {
            Ok(updated) => {
                self.saving_config = true;
                self.feedback_message = None;
                self.feedback_is_error = false;
                Some(ClientCommand::UpdateSettings {
                    raw_toml: SecretText::new(updated),
                    expected_sha256: (!self.config_sha256.is_empty())
                        .then(|| self.config_sha256.clone()),
                })
            }
            Err(message) => {
                self.show_error(&message);
                None
            }
        }
    }

    /// Removes a key from `config.toml` via [`remove_toml_key`] and builds `UpdateSettings`.
    pub fn build_remove_config_key_command(
        &mut self,
        table: &str,
        key: &str,
    ) -> Option<ClientCommand> {
        self.disarm_deletions();
        if !self.can_save_config() {
            return None;
        }
        match remove_toml_key(self.config_toml.expose(), table, key) {
            Ok(updated) => {
                self.saving_config = true;
                self.feedback_message = None;
                self.feedback_is_error = false;
                Some(ClientCommand::UpdateSettings {
                    raw_toml: SecretText::new(updated),
                    expected_sha256: (!self.config_sha256.is_empty())
                        .then(|| self.config_sha256.clone()),
                })
            }
            Err(TomlEditError::UnsafeToEdit(msg)) => {
                self.feedback_message = Some(msg);
                self.feedback_is_error = true;
                None
            }
        }
    }

    /// Stores a `browser_info` reply. It changes nothing that the user types.
    pub fn apply_browser_info(&mut self, detected: &[DetectedBrowser], profile_bytes: Option<u64>) {
        self.browser_info = Some((detected.to_vec(), profile_bytes));
    }

    /// Stores a `terminal_info` reply (trusted detected shells and platform default label).
    pub fn apply_terminal_info(&mut self, detected: &[DetectedShell], default_label: String) {
        self.terminal_info = Some((detected.to_vec(), default_label));
    }

    /// Returns whether the currently configured `[terminal] shell` is absent from the
    /// detected trusted shells list (only once `terminal_info` has loaded).
    #[must_use]
    pub fn unavailable_configured_shell(&self) -> Option<&str> {
        let configured = self.configured_terminal_shell()?;
        let (detected, _) = self.terminal_info.as_ref()?;
        let found = detected
            .iter()
            .any(|shell| shell_matches_configured(shell, configured));
        (!found).then_some(configured)
    }

    fn configured_terminal_shell(&self) -> Option<&str> {
        self.parsed_config
            .terminal
            .shell
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// "System default" followed by each trusted detected shell on this machine.
    #[must_use]
    pub fn shell_choices(&self) -> Vec<ShellChoice> {
        let configured = self.configured_terminal_shell();
        let mut choices = vec![ShellChoice {
            label: "System default".to_string(),
            id: None,
            path: None,
            selected: configured.is_none(),
        }];
        let detected = self.terminal_info.iter().flat_map(|info| &info.0);
        choices.extend(detected.map(|shell| ShellChoice {
            label: shell.label.clone(),
            id: Some(shell.id.clone()),
            path: Some(shell.path.clone()),
            selected: configured.is_some_and(|cfg| shell_matches_configured(shell, cfg)),
        }));
        choices
    }

    /// Display label for the currently configured terminal shell trigger.
    #[must_use]
    pub fn selected_shell_label(&self) -> String {
        let Some(configured) = self.configured_terminal_shell() else {
            return "System default".to_string();
        };
        if let Some((detected, _)) = self.terminal_info.as_ref()
            && let Some(shell) = detected
                .iter()
                .find(|shell| shell_matches_configured(shell, configured))
        {
            return shell.label.clone();
        }
        configured.to_string()
    }

    /// "Automatic", the detected browsers, and the configured program if it is none of
    /// them.
    #[must_use]
    pub fn browser_choices(&self) -> Vec<BrowserChoice> {
        let configured = self.parsed_config.browser.executable.as_deref();
        let mut choices = vec![BrowserChoice {
            label: "Automatic".to_string(),
            path: None,
            selected: configured.is_none(),
        }];
        let detected = self.browser_info.iter().flat_map(|info| &info.0);
        choices.extend(detected.map(|browser| BrowserChoice {
            label: browser.name.clone(),
            path: Some(browser.path.clone()),
            selected: configured == Some(std::path::Path::new(&browser.path)),
        }));
        if let Some(path) = configured
            && !choices.iter().any(|choice| choice.selected)
        {
            choices.push(BrowserChoice {
                label: "Configured".to_string(),
                path: Some(path.to_string_lossy().into_owned()),
                selected: true,
            });
        }
        choices
    }

    /// Saves `[browser] executable`; `None` removes it, which means automatic.
    pub fn select_browser(&mut self, path: Option<&str>) -> Option<ClientCommand> {
        match path {
            Some(path) => {
                let literal = toml::Value::String(path.to_string()).to_string();
                self.build_set_config_value_command("browser", "executable", &literal)
            }
            None => self.build_remove_config_key_command("browser", "executable"),
        }
    }

    /// What new tabs show, or "Custom" while the user enters an address.
    #[must_use]
    pub fn new_tab_choice(&self) -> NewTabChoice {
        match self.parsed_config.browser.new_tab_url.as_str() {
            _ if self.new_tab_custom => NewTabChoice::Custom,
            DEFAULT_NEW_TAB_URL => NewTabChoice::Google,
            "about:blank" => NewTabChoice::Blank,
            _ => NewTabChoice::Custom,
        }
    }

    /// The text of the address field for new tabs.
    #[must_use]
    pub fn new_tab_input(&self) -> &str {
        match &self.new_tab_input {
            Some(typed) => typed,
            None => saved_custom_url(&self.parsed_config.browser.new_tab_url),
        }
    }

    /// The same text, to edit it.
    pub fn new_tab_input_mut(&mut self) -> &mut String {
        self.new_tab_input.get_or_insert_with(|| {
            saved_custom_url(&self.parsed_config.browser.new_tab_url).to_string()
        })
    }

    /// Takes the choice for new tabs. "Custom" only shows the field; the others are saved.
    pub fn select_new_tab(&mut self, choice: NewTabChoice) -> Option<ClientCommand> {
        self.new_tab_custom = choice == NewTabChoice::Custom;
        if self.new_tab_custom {
            self.focus = SettingsFocus::NewTabUrl;
            return None;
        }
        self.new_tab_input = None;
        self.new_tab_sent = None;
        if self.focus == SettingsFocus::NewTabUrl {
            self.focus = SettingsFocus::None;
        }
        if choice == NewTabChoice::Google {
            self.build_remove_config_key_command("browser", "new_tab_url")
        } else {
            self.build_set_config_value_command("browser", "new_tab_url", "\"about:blank\"")
        }
    }

    /// Saves the typed address for new tabs. The text stays until the daemon has saved it.
    pub fn save_new_tab_url(&mut self) -> Option<ClientCommand> {
        let typed = self.new_tab_input.clone()?;
        let url = typed.trim();
        if url.len() > 2048 || zeal_core::web_link(url).is_none() {
            self.feedback_message =
                Some("Enter an http or https address without a password.".to_string());
            self.feedback_is_error = true;
            return None;
        }
        let literal = toml::Value::String(url.to_string()).to_string();
        let command = self.build_set_config_value_command("browser", "new_tab_url", &literal);
        if command.is_some() {
            self.new_tab_sent = Some(typed);
        }
        command
    }

    /// Saves the next zoom step.
    pub fn step_zoom(&mut self, up: bool) -> Option<ClientCommand> {
        let next = next_zoom(self.parsed_config.browser.zoom_percent, up)?;
        self.build_set_config_value_command("browser", "zoom_percent", &next.to_string())
    }

    fn origins(&self, list: OriginList) -> &[String] {
        match list {
            OriginList::Allowed => &self.parsed_config.browser.allowed_origins,
            OriginList::Blocked => &self.parsed_config.browser.blocked_origins,
        }
    }

    fn origin_input(&mut self, list: OriginList) -> &mut String {
        match list {
            OriginList::Allowed => &mut self.allowed_origin_input,
            OriginList::Blocked => &mut self.blocked_origin_input,
        }
    }

    fn save_origins(&mut self, list: OriginList, entries: Vec<String>) -> Option<ClientCommand> {
        let values = entries.into_iter().map(toml::Value::String).collect();
        let literal = toml::Value::Array(values).to_string();
        self.build_set_config_value_command("browser", list.key(), &literal)
    }

    /// Saves the typed entry of `list`. The text stays until the daemon has saved it.
    pub fn add_origin(&mut self, list: OriginList) -> Option<ClientCommand> {
        self.disarm_deletions();
        let typed = self.origin_input(list).clone();
        let entry = typed.trim().to_string();
        let problem = check_origin_entry(&entry).err().or_else(|| {
            self.origins(list)
                .contains(&entry)
                .then(|| "That entry is in the list already.".to_string())
        });
        if let Some(problem) = problem {
            self.feedback_message = Some(problem);
            self.feedback_is_error = true;
            return None;
        }
        let mut entries = self.origins(list).to_vec();
        entries.push(entry);
        let command = self.save_origins(list, entries);
        if command.is_some() {
            self.origin_sent = Some((list, typed));
        }
        command
    }

    pub fn remove_origin(&mut self, list: OriginList, entry: &str) -> Option<ClientCommand> {
        let mut entries = self.origins(list).to_vec();
        entries.retain(|existing| existing != entry);
        self.save_origins(list, entries)
    }

    /// Forgets every first click of a deletion.
    fn disarm_deletions(&mut self) {
        self.clear_profile_armed = None;
        self.history_armed = None;
    }

    /// Asks for the history of `workspace_root` that matches the search field.
    #[must_use]
    pub fn build_history_command(&self, workspace_root: &str) -> ClientCommand {
        ClientCommand::GetBrowserHistory {
            workspace_root: workspace_root.to_string(),
            query: self.history_query.trim().into(),
        }
    }

    /// Stores a `browser_history` reply.
    pub fn apply_browser_history(&mut self, workspace_root: &str, entries: &[BrowserHistoryEntry]) {
        self.browser_history = Some((workspace_root.to_string(), entries.to_vec()));
    }

    /// Whether the next click runs `deletion` for `workspace_root`.
    #[must_use]
    pub fn history_armed(&self, workspace_root: &str, deletion: HistoryDeletion) -> bool {
        self.history_armed
            .as_ref()
            .is_some_and(|(root, armed)| root == workspace_root && *armed == deletion)
    }

    fn confirm_history(&mut self, workspace_root: &str, deletion: HistoryDeletion) -> bool {
        let confirmed = self.history_armed(workspace_root, deletion);
        self.disarm_deletions();
        if !confirmed {
            self.history_armed = Some((workspace_root.to_string(), deletion));
        }
        confirmed
    }

    /// The first click arms, the second deletes and asks for the new list.
    pub fn click_delete_history(
        &mut self,
        workspace_root: &str,
        deletion: HistoryDeletion,
    ) -> Vec<ClientCommand> {
        if workspace_root.is_empty() {
            return Vec::new();
        }
        let workspace_root_owned = workspace_root.to_string();
        let command = match deletion {
            HistoryDeletion::Entry(entry_id) => ClientCommand::DeleteBrowserHistoryEntry {
                workspace_root: workspace_root_owned,
                entry_id,
            },
            HistoryDeletion::All => ClientCommand::ClearBrowserHistory {
                workspace_root: workspace_root_owned,
            },
            HistoryDeletion::Retention(days) => return self.select_retention(workspace_root, days),
        };
        if !self.confirm_history(workspace_root, deletion) {
            return Vec::new();
        }
        self.feedback_message = None;
        self.feedback_is_error = false;
        vec![command, self.build_history_command(workspace_root)]
    }

    /// Saves how long history is kept. A shorter time deletes entries, so it needs a
    /// second click.
    pub fn select_retention(&mut self, workspace_root: &str, days: u16) -> Vec<ClientCommand> {
        let shorter = days < self.parsed_config.browser.history_retention_days;
        if shorter && !self.confirm_history(workspace_root, HistoryDeletion::Retention(days)) {
            return Vec::new();
        }
        let mut commands: Vec<ClientCommand> = self
            .build_set_config_value_command("browser", "history_retention_days", &days.to_string())
            .into_iter()
            .collect();
        if !commands.is_empty() && !workspace_root.is_empty() {
            commands.push(self.build_history_command(workspace_root));
        }
        commands
    }

    /// Whether the next click deletes the profile of `workspace_root`.
    #[must_use]
    pub fn clear_profile_armed(&self, workspace_root: &str) -> bool {
        self.clear_profile_armed.as_deref() == Some(workspace_root)
    }

    /// The first click arms, the second deletes the profile and asks for the new size.
    pub fn click_clear_profile(&mut self, workspace_root: &str) -> Vec<ClientCommand> {
        if workspace_root.is_empty() {
            return Vec::new();
        }
        if !self.clear_profile_armed(workspace_root) {
            self.history_armed = None;
            self.clear_profile_armed = Some(workspace_root.to_string());
            return Vec::new();
        }
        self.disarm_deletions();
        self.feedback_message = None;
        self.feedback_is_error = false;
        vec![
            ClientCommand::ClearBrowserProfile {
                workspace_root: workspace_root.to_string(),
            },
            ClientCommand::GetBrowserInfo {
                workspace_root: Some(workspace_root.to_string()),
            },
        ]
    }

    /// Opens the "Add account" form of `backend`.
    pub fn begin_account_form(&mut self, backend: BackendKind) {
        self.account_form = AccountForm {
            backend: Some(backend),
            ..AccountForm::default()
        };
        self.focus = SettingsFocus::AccountName;
        self.feedback_message = None;
        self.feedback_is_error = false;
    }

    pub fn cancel_account_form(&mut self) {
        self.account_form = AccountForm::default();
        if matches!(
            self.focus,
            SettingsFocus::AccountName | SettingsFocus::AccountFolder
        ) {
            self.focus = SettingsFocus::None;
        }
    }

    /// Saves the account in the form. The form stays until the saved settings list it.
    pub fn build_add_account_command(&mut self) -> Option<ClientCommand> {
        let backend = self.account_form.backend?;
        if !self.can_save_config() {
            return None;
        }
        let updated = add_account_toml(
            self.config_toml.expose(),
            backend,
            &self.account_form.name,
            &self.account_form.folder,
        );
        self.save_account_edit(updated)
    }

    /// Forgets one account. Its folder, sign-in and chats stay.
    pub fn build_remove_account_command(
        &mut self,
        backend: BackendKind,
        name: &str,
    ) -> Option<ClientCommand> {
        if !self.can_save_config() {
            return None;
        }
        let updated = set_account_toml(self.config_toml.expose(), backend, name, None);
        self.save_account_edit(updated)
    }

    fn save_account_edit(&mut self, updated: Result<String, String>) -> Option<ClientCommand> {
        match updated {
            Ok(updated) => {
                self.saving_config = true;
                self.feedback_message = None;
                self.feedback_is_error = false;
                Some(ClientCommand::UpdateSettings {
                    raw_toml: SecretText::new(updated),
                    expected_sha256: (!self.config_sha256.is_empty())
                        .then(|| self.config_sha256.clone()),
                })
            }
            Err(message) => {
                self.show_error(&message);
                None
            }
        }
    }

    /// Starts masked API key entry for `provider`.
    pub fn begin_api_key_entry(&mut self, provider: LlmProviderKind) {
        self.api_key_entry = Some(ApiKeyEntry::new(provider));
        self.focus = SettingsFocus::ApiKey(provider);
        self.feedback_message = None;
        self.feedback_is_error = false;
    }

    /// Cancels and wipes any in-progress API key entry.
    pub fn cancel_api_key_entry(&mut self) {
        self.api_key_entry = None;
        if matches!(self.focus, SettingsFocus::ApiKey(_)) {
            self.focus = SettingsFocus::None;
        }
    }

    /// Edits the active masked API key buffer.
    pub fn edit_api_key(&mut self, edit: impl FnOnce(&mut String)) {
        if let Some(entry) = &mut self.api_key_entry {
            entry.edit(edit);
        }
    }

    /// Returns the masked dot preview of the active API key input, if any.
    #[must_use]
    pub fn masked_api_key(&self) -> Option<String> {
        self.api_key_entry.as_ref().map(ApiKeyEntry::masked)
    }

    /// Submits and immediately wipes the active API key buffer.
    pub fn submit_api_key_entry(&mut self) -> Option<ClientCommand> {
        let entry = self.api_key_entry.take()?;
        if matches!(self.focus, SettingsFocus::ApiKey(_)) {
            self.focus = SettingsFocus::None;
        }
        let provider = entry.provider;
        let key = entry.into_secret();
        let trimmed = key.trim().to_string();
        if trimmed.is_empty() {
            self.feedback_message = Some("API key cannot be empty.".to_string());
            self.feedback_is_error = true;
            return None;
        }
        self.saving_api_key = true;
        self.feedback_message = Some(format!("Saving {} API key…", provider_label(provider)));
        self.feedback_is_error = false;
        Some(ClientCommand::SetProviderApiKey {
            provider,
            api_key: SecretText::new(trimmed),
        })
    }

    /// Builds `ToggleSkill` if the skill is `Active` or `Disabled`.
    pub fn build_toggle_skill_commands(
        &mut self,
        skill: &SkillInfo,
        session_id: Option<&str>,
        workspace_root: Option<&str>,
    ) -> Vec<ClientCommand> {
        let enabled = match skill.state {
            SkillState::Active => false,
            SkillState::Disabled => true,
            SkillState::Shadowed | SkillState::Untrusted | SkillState::Invalid => {
                self.feedback_message =
                    Some("Only an active or disabled skill can be toggled.".to_string());
                self.feedback_is_error = true;
                return Vec::new();
            }
        };
        let mut cmds = vec![ClientCommand::ToggleSkill {
            skill_id: skill.name.clone(),
            enabled,
            workspace_root: workspace_root.map(str::to_string),
        }];
        if let Some(sid) = session_id {
            cmds.push(self.build_refresh_extensions_command(sid));
        }
        cmds
    }

    /// Saves the currently edited global skill after live frontmatter validation.
    pub fn build_save_selected_skill_command(&mut self) -> Option<ClientCommand> {
        let name = self.selected_skill_name.clone()?;
        let scope = self.selected_skill_scope?;
        if !can_edit_skill(scope) {
            self.feedback_message = Some("Only global skills can be edited.".to_string());
            self.feedback_is_error = true;
            return None;
        }
        let check = validate_skill_markdown(Some(&name), &self.skill_editor_text);
        if !check.valid {
            self.feedback_message = Some(check.errors.join(" "));
            self.feedback_is_error = true;
            return None;
        }
        if !self.can_save_skill() {
            return None;
        }
        self.saving_skill = true;
        self.skill_sent = Some((name.clone(), self.skill_editor_text.clone()));
        self.feedback_message = Some(format!("Saving skill '{name}'…"));
        self.feedback_is_error = false;
        Some(ClientCommand::SaveSkill {
            name,
            content: SecretText::new(self.skill_editor_text.clone()),
            expected_sha256: Some(self.skill_editor_sha256.clone()),
        })
    }

    /// Saves the New Skill form after validation.
    pub fn build_save_new_skill_command(&mut self) -> Option<ClientCommand> {
        if !self.can_save_skill() {
            return None;
        }
        match self.new_skill_form.build_save_command() {
            Ok(cmd) => {
                self.new_skill_sent = Some(self.new_skill_form.clone());
                self.saving_skill = true;
                self.feedback_message = Some("Creating skill…".to_string());
                self.feedback_is_error = false;
                Some(cmd)
            }
            Err(errors) => {
                self.feedback_message = Some(errors.join(" "));
                self.feedback_is_error = true;
                None
            }
        }
    }

    /// Applies `SettingsSnapshot` or `SettingsReloaded`, preserving unsaved raw TOML edits.
    /// Returns the parsed [`ZealConfig`] if it is in effect.
    pub fn apply_settings_update(
        &mut self,
        raw_toml: SecretText,
        sha256: String,
        provider_keys: Vec<ProviderKeyStatus>,
        restart_required: Vec<String>,
        problem: Option<String>,
        reloaded: bool,
    ) -> Option<ZealConfig> {
        self.config_loaded = true;
        self.saving_config = false;
        self.saving_api_key = false;

        let parsed = match problem {
            None => toml::from_str::<ZealConfig>(raw_toml.expose()).ok(),
            Some(_) => None,
        };
        self.config_problem = problem;
        if let Some(cfg) = &parsed {
            self.parsed_config = cfg.clone();
            if let Some(backend) = self.account_form.backend
                && cfg
                    .accounts
                    .dir_for_name(backend, self.account_form.name.trim())
                    .is_some()
            {
                self.cancel_account_form();
            }
            if self.focus != SettingsFocus::AccentHex {
                self.accent_input = cfg.appearance.accent_color.clone();
            }
            if self.focus != SettingsFocus::DefaultModel {
                self.default_model_input = cfg.llm.default_model.clone();
            }
            if let Some((list, typed)) = self.origin_sent.clone()
                && self.origins(list).iter().any(|entry| entry == typed.trim())
            {
                self.origin_sent = None;
                // Text typed since then is a new entry.
                if *self.origin_input(list) == typed {
                    self.origin_input(list).clear();
                }
            }
            if let Some(typed) = self
                .new_tab_sent
                .take_if(|typed| cfg.browser.new_tab_url == typed.trim())
                && self.new_tab_input.as_ref() == Some(&typed)
            {
                // Text typed since then is a new entry.
                self.new_tab_input = None;
            }
            self.host_saved(&cfg.sandbox.network_allowlist);
        }

        let own_save = self
            .raw_editor_sent
            .as_ref()
            .is_some_and(|sent| sent.as_str() == raw_toml.expose());
        // Any other text is not the answer yet.
        if own_save {
            self.raw_editor_sent = None;
        }
        if self.raw_editor_open || self.raw_editor_dirty {
            if own_save {
                // Text typed since then is a change of the file as it is now.
                self.raw_editor_base_sha256 = sha256.clone();
                self.raw_editor_dirty = self.raw_editor_text.as_str() != raw_toml.expose();
                self.raw_editor_outdated = false;
            } else if !self.raw_editor_dirty || self.raw_editor_text.as_str() == raw_toml.expose() {
                self.raw_editor_text = HiddenString::new(raw_toml.expose().to_string());
                self.raw_editor_base_sha256 = sha256.clone();
                self.raw_editor_dirty = false;
                self.raw_editor_outdated = false;
            } else if sha256 != self.raw_editor_base_sha256 {
                self.raw_editor_outdated = true;
                self.feedback_message = Some(
                    "config.toml changed elsewhere; your unsaved edits were kept. Reload to sync."
                        .to_string(),
                );
                self.feedback_is_error = true;
            }
        }

        self.config_toml = raw_toml;
        self.config_sha256 = sha256;
        self.provider_keys = provider_keys;
        self.restart_required = restart_required;

        if reloaded && !self.raw_editor_outdated && !self.feedback_is_error {
            self.feedback_message = None;
        }
        parsed
    }

    /// Applies `ProfileStatsReport`.
    pub fn apply_profile_stats(&mut self, stats: ProfileStats) {
        if let Some(sel) = self.selected_day.as_deref()
            && !stats.daily_heatmap.iter().any(|b| b.day == sel)
        {
            self.selected_day = None;
        }
        self.profile_stats = Some(stats);
    }

    /// Applies `UsageReport`.
    pub fn apply_usage_report(&mut self, days: u32, rows: Vec<UsageRow>) {
        self.usage_days = if days >= MAX_USAGE_DAYS { 0 } else { days };
        self.usage_rows = rows;
    }

    /// Applies `ExtensionList`, discarding stale replies from a previous session.
    pub fn apply_extension_list(
        &mut self,
        servers: Vec<McpServerInfo>,
        plugins: Vec<PluginInfo>,
        skills: Vec<SkillInfo>,
    ) {
        if self.stale_extensions > 0 {
            self.stale_extensions -= 1;
            return;
        }
        if self.pending_extensions > 0 {
            self.pending_extensions -= 1;
        }
        self.mcp_servers = servers;
        self.plugins = plugins;
        self.skills = skills;
    }

    /// Applies `SkillContent` when it is the currently requested skill.
    pub fn apply_skill_content(
        &mut self,
        name: String,
        scope: ExtensionScope,
        path: String,
        content: SecretText,
        sha256: String,
    ) {
        if self.expected_skill_name.as_deref() != Some(name.as_str()) || self.skill_editor_dirty {
            return;
        }
        self.expected_skill_name = None;
        self.selected_skill_name = Some(name);
        self.selected_skill_scope = Some(scope);
        self.selected_skill_path = Some(path);
        let text = content.into_inner();
        self.skill_editor_original = text.clone();
        self.skill_editor_text = text;
        self.skill_editor_sha256 = sha256;
        self.skill_editor_dirty = false;
    }

    /// Applies `SkillSaved`.
    pub fn apply_skill_saved(&mut self, name: String, path: String, sha256: String) {
        self.saving_skill = false;
        if let Some((sent_name, sent_text)) = self.skill_sent.take()
            && sent_name == name
            && self.selected_skill_name.as_deref() == Some(name.as_str())
        {
            self.skill_editor_dirty = self.skill_editor_text != sent_text;
            self.skill_editor_original = sent_text;
            self.skill_editor_sha256 = sha256;
        }
        // Text typed since then stays in the form.
        if let Some(sent) = self.new_skill_sent.take()
            && sent.name.trim() == name
            && self.new_skill_form == sent
        {
            self.new_skill_open = false;
            self.new_skill_form.clear();
            self.focus = SettingsFocus::None;
        }
        self.feedback_message = Some(format!(
            "Saved skill '{}' ({}).",
            sanitize_single_line(&name),
            sanitize_single_line(&path)
        ));
        self.feedback_is_error = false;
    }

    /// Applies `AuditLogReport`.
    pub fn apply_audit_log(&mut self, entries: Vec<AuditLogEntry>) {
        self.audit_log = entries;
    }

    /// Applies `MemoryList`, discarding stale replies from a previous session.
    pub fn apply_memory_list(&mut self, memories: Vec<MemoryEntry>) {
        if self.stale_memories > 0 {
            self.stale_memories -= 1;
            return;
        }
        if self.pending_memories > 0 {
            self.pending_memories -= 1;
        }
        self.memories = memories;
    }

    /// Applies `DiskUsageReportEvent`, discarding stale replies from a previous workspace.
    pub fn apply_disk_usage(&mut self, report: DiskUsageReport) {
        if self.stale_storage > 0 {
            self.stale_storage -= 1;
            return;
        }
        if self.pending_storage > 0 {
            self.pending_storage -= 1;
        }
        self.disk_usage = Some(report);
    }

    /// Applies `OrphanWorktreesCleaned`.
    pub fn apply_orphan_cleanup(&mut self, removed: u32, kept: Vec<KeptWorktree>) {
        if self.stale_cleanups > 0 {
            self.stale_cleanups -= 1;
            return;
        }
        if !self.cleaning_worktrees {
            return;
        }
        self.cleaning_worktrees = false;
        let kept_count = kept.len();
        self.last_cleanup = Some((removed, kept));
        self.feedback_message = Some(format!(
            "Worktree cleanup: {removed} removed, {kept_count} kept."
        ));
        self.feedback_is_error = false;
    }

    /// Clears all in-flight saving/action flags and shows the rejection reason.
    pub fn apply_rejection(&mut self, reason: &str) {
        // What was sent stays known, because another command can be the refused one.
        self.saving_config = false;
        // A list that was refused never arrives.
        self.forget_requests();
        self.saving_skill = false;
        self.saving_api_key = false;
        self.cleaning_worktrees = false;
        self.origin_sent = None;
        self.new_tab_sent = None;
        self.disarm_deletions();
        self.feedback_message = Some(format!("Refused: {}", sanitize_single_line(reason)));
        self.feedback_is_error = true;
    }

    fn forget_requests(&mut self) {
        self.pending_extensions = 0;
        self.stale_extensions = 0;
        self.pending_memories = 0;
        self.stale_memories = 0;
        self.pending_storage = 0;
        self.stale_storage = 0;
        self.stale_cleanups = 0;
    }

    /// Clears all in-flight flags and wipes any typed API key on disconnect.
    pub fn apply_disconnect(&mut self) {
        self.saving_config = false;
        self.raw_editor_sent = None;
        self.skill_sent = None;
        self.new_skill_sent = None;
        self.expected_skill_name = None;
        self.origin_sent = None;
        self.new_tab_sent = None;
        self.disarm_deletions();
        // No reply comes any more.
        self.forget_requests();
        self.saving_skill = false;
        self.saving_api_key = false;
        self.cleaning_worktrees = false;
        self.github_saving = false;
        self.github_read_token_draft.as_mut_string().clear();
        self.github_write_token_draft.as_mut_string().clear();
        self.github_repo_draft.clear();
        self.api_key_entry = None;
        if matches!(self.focus, SettingsFocus::ApiKey(_)) {
            self.focus = SettingsFocus::None;
        }
    }
}

/// Lines of a text editor as shown on the screen, with a mark at `cursor` (line and byte
/// position). Secrets are hidden. The mark stands after the line of one, because it would
/// split the secret.
#[must_use]
pub fn editor_lines(text: &str, cursor: Option<(usize, usize)>, placeholder: &str) -> Vec<String> {
    const MARK: char = '▏';
    if text.is_empty() {
        return vec![if cursor.is_some() {
            format!("{MARK}{placeholder}")
        } else {
            placeholder.to_string()
        }];
    }
    let shown = redact_secrets(text);
    let shown: Vec<&str> = shown.split('\n').collect();
    let plain: Vec<&str> = text.split('\n').collect();
    let same_lines = shown.len() == plain.len();
    let reveal = |line: &str| reveal_hidden_characters(line.strip_suffix('\r').unwrap_or(line));
    let lines = shown.iter().enumerate();
    lines
        .map(|(index, line)| match cursor {
            Some((at, offset)) if same_lines && at == index => {
                if *line == plain[index]
                    && let Some((before, after)) = line.split_at_checked(offset)
                {
                    format!("{}{MARK}{}", reveal(before), reveal(after))
                } else {
                    format!("{}{MARK}", reveal(line))
                }
            }
            _ => reveal(line),
        })
        .collect()
}

/// Human-readable label for an LLM provider.
#[must_use]
pub const fn provider_label(provider: LlmProviderKind) -> &'static str {
    match provider {
        LlmProviderKind::Anthropic => "Anthropic",
        LlmProviderKind::OpenAi => "OpenAI",
        LlmProviderKind::Gemini => "Gemini",
    }
}

/// Human-readable label for where an API key is resolved from.
#[must_use]
pub const fn api_key_source_label(source: ApiKeySource) -> &'static str {
    match source {
        ApiKeySource::None => "Not set",
        ApiKeySource::Environment => "Environment",
        ApiKeySource::Keychain => "Keychain",
    }
}

/// Formats `1_234_567` as `"1.2M"`.
#[must_use]
pub fn format_compact_number(value: u64) -> String {
    for (unit, suffix) in [(1_000_000_000, "B"), (1_000_000, "M"), (1_000, "k")] {
        if value >= unit {
            return format!("{}.{}{suffix}", value / unit, (value % unit) / (unit / 10));
        }
    }
    value.to_string()
}

/// Formats byte sizes in human-readable binary units.
#[must_use]
pub fn format_bytes(value: u64) -> String {
    for (unit, suffix) in [
        (1u64 << 30, "GiB"),
        (1u64 << 20, "MiB"),
        (1u64 << 10, "KiB"),
    ] {
        if value >= unit {
            return format!("{}.{} {suffix}", value / unit, (value % unit) * 10 / unit);
        }
    }
    format!("{value} B")
}

/// Formats cost in micro-dollars as `"$1.23"` or `"-"`.
#[must_use]
pub fn format_cost_micros(micros: Option<u64>) -> String {
    micros.map_or_else(
        || "-".to_string(),
        |m| format!("${}.{:02}", m / 1_000_000, (m % 1_000_000) / 10_000),
    )
}

/// Logical font size (px) for Settings navigation rail labels.
pub const NAV_LABEL_FONT_SIZE: f32 = 15.0;

/// Minimum width (logical px) of the Settings navigation rail so long labels
/// such as `History & Site Data` remain legible without clipping.
pub const NAV_RAIL_MIN_WIDTH: f32 = 222.0;

/// Maximum width (logical px) of the Settings navigation rail.
pub const NAV_RAIL_MAX_WIDTH: f32 = 280.0;

/// Computes the Settings navigation rail width for a viewport `width`.
#[must_use]
pub fn nav_rail_width(width: f32) -> f32 {
    (width * 0.25).clamp(NAV_RAIL_MIN_WIDTH, NAV_RAIL_MAX_WIDTH)
}

/// Returns `true` if `query` matches the pinned `Raw config.toml` editor row.
#[must_use]
pub fn raw_match_query(query: &str) -> bool {
    let trimmed = query.trim();
    !trimmed.is_empty()
        && trimmed
            .split_whitespace()
            .all(|word| "raw config.toml editor configuration".contains(&word.to_lowercase()))
}

/// Computes the child index inside the scrollable Settings navigation rail list
/// for the currently highlighted row (accounting for group headings when not
/// searching, the `Raw config.toml` match row when searching, and bounds safety).
#[must_use]
pub fn nav_scroll_child_index(
    query: &str,
    section: SettingsSection,
    focus: SettingsFocus,
    search_index: usize,
    raw_editor_open: bool,
) -> Option<usize> {
    let searching = !query.trim().is_empty();
    if searching {
        let count = SettingsSection::results(query).len() + usize::from(raw_match_query(query));
        if count == 0 {
            return Some(0);
        }
        return Some(search_index.min(count - 1));
    }
    if raw_editor_open && focus != SettingsFocus::SectionSearch {
        return None;
    }
    let idx = if focus == SettingsFocus::SectionSearch {
        search_index
    } else {
        section.index()
    }
    .min(SettingsSection::ALL.len().saturating_sub(1));
    let headings = 1 + SettingsSection::ALL
        .windows(2)
        .take(idx)
        .filter(|pair| pair[0].group() != pair[1].group())
        .count();
    Some(idx + headings)
}

/// Matches a skill against the Skills Hub filter query.
#[must_use]
pub fn skill_matches_filter(skill: &SkillInfo, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    let scope_label = match skill.scope {
        ExtensionScope::Global => "global",
        ExtensionScope::Plugin => "plugin",
        ExtensionScope::Project => "project",
    };
    let desc = skill.detail.as_deref().unwrap_or(&skill.description);
    skill.name.to_lowercase().contains(&q)
        || desc.to_lowercase().contains(&q)
        || skill.description.to_lowercase().contains(&q)
        || scope_label.contains(&q)
}

/// Matches a linked plugin or global MCP entry against the Plugins filter query.
#[must_use]
pub fn plugin_matches_filter(
    name: &str,
    source_label: &str,
    scope_label: &str,
    purpose: Option<&str>,
    target: Option<&str>,
    tools: &[String],
    query: &str,
) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    name.to_lowercase().contains(&q)
        || source_label.to_lowercase().contains(&q)
        || scope_label.to_lowercase().contains(&q)
        || purpose.is_some_and(|p| p.to_lowercase().contains(&q))
        || target.is_some_and(|t| t.to_lowercase().contains(&q))
        || tools.iter().any(|tool| tool.to_lowercase().contains(&q))
}

/// Matches an MCP server against the MCP Servers filter query.
#[must_use]
pub fn mcp_matches_filter(srv: &McpServerInfo, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    let scope_label = match srv.scope {
        ExtensionScope::Global => "global",
        ExtensionScope::Plugin => "plugin",
        ExtensionScope::Project => "project",
    };
    srv.name.to_lowercase().contains(&q)
        || srv.target.to_lowercase().contains(&q)
        || scope_label.contains(&q)
        || srv
            .tools
            .iter()
            .any(|tool| tool.to_lowercase().contains(&q))
}

/// Matches a hook lifecycle stage against the Hooks filter query.
#[must_use]
pub fn hook_stage_matches_filter(
    name: &str,
    description: &str,
    scope_note: &str,
    query: &str,
) -> bool {
    let q = query.trim().to_lowercase();
    q.is_empty()
        || name.to_lowercase().contains(&q)
        || description.to_lowercase().contains(&q)
        || scope_note.to_lowercase().contains(&q)
}

/// Matches a GitHub review account using only safe, visible non-secret account,
/// status, verified login, and repository labels. Never indexes credentials,
/// token drafts, or error payloads.
#[must_use]
pub fn github_account_matches_filter(account: &GitHubAccountSummary, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    let conn_label = if account.disconnected {
        "disconnected"
    } else if account.read_configured {
        "connected"
    } else {
        "not configured"
    };
    let read_status = if account.read_configured {
        "read"
    } else if account.disconnected {
        "read signed out"
    } else {
        "read not set"
    };
    let write_status = if account.write_configured && account.identity_matched {
        "write identity matched"
    } else if account.write_configured {
        "write identity mismatch"
    } else {
        "write disabled"
    };
    account.label.to_lowercase().contains(&q)
        || conn_label.contains(&q)
        || read_status.contains(&q)
        || write_status.contains(&q)
        || (account.read_configured
            && account
                .read_login
                .as_deref()
                .is_some_and(|login| login.to_lowercase().contains(&q)))
        || (account.write_configured
            && account.identity_matched
            && account
                .write_login
                .as_deref()
                .is_some_and(|login| login.to_lowercase().contains(&q)))
        || account
            .write_repos
            .iter()
            .any(|repo| repo.to_lowercase().contains(&q))
}

/// Matches a static GitHub credential settings row label/description.
/// Never indexes credential values or draft tokens.
#[must_use]
pub fn github_setting_matches_filter(title: &str, description: &str, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    q.is_empty() || title.to_lowercase().contains(&q) || description.to_lowercase().contains(&q)
}
