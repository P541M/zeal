//! Shared IPC wire protocol types and framing for Zeal.

pub mod frame;
pub mod model;
pub mod permission;
pub mod recovery;
pub mod redact;
pub mod sanitize;

pub use frame::{MAX_FRAME_BYTES, ProtocolError, read_frame, write_frame};
pub use model::{ModelIdentity, ModelReport, explicit_model, identify_model, same_model};
pub use permission::PermissionRequestDetails;
pub use redact::{StreamRedactor, redact_secrets};
pub use sanitize::{StreamTerminalSanitizer, sanitize_single_line_text, sanitize_terminal_text};

use serde::{Deserialize, Serialize};

/// Current Zeal daemon IPC protocol version.
pub const PROTOCOL_VERSION: u32 = 45;

/// Completion state for desktop first-run setup (`[desktop] setup_status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupStatus {
    Dismissed,
    Complete,
}

/// Kind of client connecting to `zeal-daemon`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientKind {
    Tui,
    Gui,
    Cli,
    Test,
}

/// Initial handshake sent by every IPC client upon connecting to the daemon.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol_version: u32,
    pub client_kind: ClientKind,
    pub control_token: String,
}

impl std::fmt::Debug for Hello {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hello")
            .field("protocol_version", &self.protocol_version)
            .field("client_kind", &self.client_kind)
            .field("control_token", &"<redacted>")
            .finish()
    }
}

/// Daemon response to a client [`Hello`] handshake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HelloResponse {
    Accepted { daemon_pid: u32 },
    Rejected { reason: String },
}

/// Route of a side chat question, separate from the session's own selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideChatTarget {
    pub backend: BackendKind,
    /// `None`: the default model of that backend.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub acp_agent: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
}

/// Autonomy policy controlling how much freedom an agent session has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AutonomyMode {
    Plan,
    Supervised,
    AutoWorkspace,
    Yolo,
}

/// Agent backend implementation driving a session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    Native,
    #[default]
    Claude,
    Codex,
    Acp,
    Echo,
}

impl BackendKind {
    /// Returns the stable lowercase string identifier for this backend.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Acp => "acp",
            Self::Echo => "echo",
        }
    }
}

/// Direct LLM API provider supported by Zeal's native agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmProviderKind {
    Anthropic,
    OpenAi,
    Gemini,
}

impl LlmProviderKind {
    /// Returns the stable lowercase string identifier for this provider.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAi => "openai",
            Self::Gemini => "gemini",
        }
    }
}

/// Scope applied when approving a pending permission request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionScope {
    #[default]
    Once,
    Session,
}

/// Final recorded decision for a tool permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    AllowOnce,
    AllowSession,
    Deny,
}

/// Lifecycle status of an individual agent tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    Running,
    Completed,
    Cancelled,
    Denied,
    Failed,
}

/// Category of an interrupted or failed turn surfaced for recovery UX.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnFailureKind {
    Auth,
    RateLimit,
    Interrupted,
    DaemonRestarted,
    Other,
}

/// Authoritative sidebar status for a session, owned by `zeal-core`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionActivity {
    /// Idle, queued-only, or manually cancelled — sidebar shows the relative timestamp.
    #[default]
    Idle,
    /// A turn (startup, reasoning, tools, streaming, or compacting) is actively running.
    Working,
    /// Waiting on one or more permission approvals or user input.
    WaitingApproval,
    /// Paused (for example a parked background task).
    Paused,
    /// Stopped unexpectedly (interrupted or daemon restarted).
    Interrupted,
    /// Most recent turn failed.
    Failed,
    /// Most recent turn completed successfully.
    Completed,
}

/// Summary metadata for a persisted session returned by `ListSessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub title: String,
    pub workspace_root: String,
    pub autonomy_mode: AutonomyMode,
    pub active_backend: BackendKind,
    pub model: Option<String>,
    #[serde(default)]
    pub acp_agent: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub last_message_at: i64,
    pub created_at: i64,
    /// Named CLI account folder the chat is bound to, or `None` for the default account.
    #[serde(default)]
    pub account: Option<String>,
    /// Authoritative sidebar activity owned by `zeal-core`.
    #[serde(default)]
    pub activity: SessionActivity,
}

/// Full-text search match returned by `SearchSessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSearchMatch {
    pub session_id: String,
    pub title: String,
    pub workspace_root: String,
    pub snippet: String,
    pub created_at: i64,
}

/// Category of an autocomplete suggestion returned by `ResolveMentionQuery`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MentionSuggestionKind {
    File,
    Folder,
    Symbol,
    Git,
    Plugin,
    Builtin,
}

/// One autocomplete item returned by `ResolveMentionQuery`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MentionSuggestion {
    pub kind: MentionSuggestionKind,
    pub label: String,
    pub detail: String,
    pub insert_text: String,
}

/// Identifies a workspace in trust commands, either through one of its sessions
/// or directly by path (used by `zeal trust`, which has no session).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkspaceRef {
    Session { session_id: String },
    Path { workspace_root: String },
}

/// Trust state of a workspace's repo-local executable configuration (D19).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceTrustState {
    /// The workspace has no `.zeal/config.toml` or `.zeal/hooks.toml`.
    NotRequired,
    /// The current file contents match the hash the user trusted.
    Trusted,
    /// Project configuration exists and was never trusted.
    Untrusted,
    /// Project configuration changed after it was trusted.
    Changed,
    /// Project configuration cannot be read or parsed and can never be trusted as is.
    Invalid,
}

impl WorkspaceTrustState {
    /// Returns `true` when sessions in the workspace are limited to Plan mode.
    #[must_use]
    pub const fn is_restricted(self) -> bool {
        matches!(self, Self::Untrusted | Self::Changed | Self::Invalid)
    }
}

/// One repo-local configuration file shown to the user before granting trust.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectConfigFile {
    pub path: String,
    pub content: String,
}

/// Reason a checkpoint was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointKind {
    /// Taken at the start of a turn.
    Turn,
    /// Taken before a shell command.
    PreShell,
    /// Taken automatically before a rewind so the rewind can be undone.
    Safety,
}

/// Checkpoint metadata shown in the rewind picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointSummary {
    pub checkpoint_id: String,
    pub kind: CheckpointKind,
    pub summary: String,
    pub created_at: i64,
    /// Number of files the snapshot could not or must not cover.
    pub skipped_files: u32,
}

/// Lifecycle stage a hook runs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookStage {
    PreTool,
    PostEdit,
    OnStop,
    PreMerge,
}

impl HookStage {
    /// Returns the stable identifier used in `hooks.toml`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreTool => "pre_tool",
            Self::PostEdit => "post_edit",
            Self::OnStop => "on_stop",
            Self::PreMerge => "pre_merge",
        }
    }
}

/// Checkout isolation mode for a queued background task.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskIsolation {
    #[default]
    Worktree,
    Local,
}

/// Lifecycle status of a queued background task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Queued,
    Running,
    Parked,
    Done,
    Failed,
    Cancelled,
}

impl TaskStatus {
    /// Returns the stable lowercase string identifier for this task status.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Parked => "parked",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Wire summary for a background task in the task queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSummary {
    pub id: String,
    pub workspace_root: String,
    pub prompt: String,
    #[serde(default)]
    pub backend: Option<BackendKind>,
    #[serde(default)]
    pub acp_agent: Option<String>,
    pub isolation: TaskIsolation,
    pub autonomy_mode: AutonomyMode,
    pub status: TaskStatus,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub worktree_id: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    pub created_at: i64,
    #[serde(default)]
    pub finished_at: Option<i64>,
}

/// Discrete lifecycle status for one structured plan entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanEntryStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
    Cancelled,
}

/// One step in a structured task plan emitted by an agent backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanEntry {
    pub content: String,
    pub status: PlanEntryStatus,
    #[serde(default)]
    pub active_form: Option<String>,
}

/// Lifecycle status of a delegated child subagent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl SubagentStatus {
    /// Returns the stable lowercase string identifier for this status.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Returns `true` while the delegated subagent is actively executing.
    #[must_use]
    pub const fn is_running(self) -> bool {
        matches!(self, Self::Running)
    }

    /// Parses a persisted lowercase subagent status string.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "running" => Some(Self::Running),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "cancelled" | "canceled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

/// Compact redacted activity step recorded for a delegated child subagent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentActivityStep {
    pub tool_name: String,
    pub summary: String,
    #[serde(default)]
    pub completed: bool,
    #[serde(default)]
    pub is_error: bool,
}

/// Wire summary for a delegated child subagent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentSummary {
    pub agent_id: String,
    #[serde(default)]
    pub parent_agent_id: Option<String>,
    pub session_id: String,
    pub backend: BackendKind,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub acp_agent: Option<String>,
    #[serde(default)]
    pub worktree_id: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    pub autonomy_mode: AutonomyMode,
    pub status: SubagentStatus,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub diff_stat: Option<String>,
    #[serde(default)]
    pub plan: Vec<PlanEntry>,
    #[serde(default)]
    pub recent_activity: Vec<SubagentActivityStep>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub finished_at: Option<i64>,
}

/// Severity level of an inline cross-agent review finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewSeverity {
    Info,
    Warning,
    Critical,
}

/// One inline review comment targeting a file (and optional line) in a diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFinding {
    pub file: String,
    #[serde(default)]
    pub line: Option<u32>,
    pub severity: ReviewSeverity,
    pub comment: String,
}

/// Persisted summary of a cross-agent diff review run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossReviewSummary {
    pub id: String,
    pub session_id: String,
    pub worktree_id: String,
    pub author_backend: BackendKind,
    pub reviewer_backend: BackendKind,
    pub status: String,
    pub findings: Vec<ReviewFinding>,
    pub created_at: i64,
}

/// Checkout isolation mode for a session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckoutMode {
    #[default]
    Local,
    Worktree,
}

/// Lifecycle status of a managed Git worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeStatus {
    Active,
    Merged,
    Discarded,
}

/// Metadata summary for a managed Git worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeSummary {
    pub id: String,
    pub session_id: String,
    pub path: String,
    pub branch: String,
    pub base_oid: String,
    pub changed_files: u32,
    pub status: WorktreeStatus,
    pub created_at: i64,
}

/// Kind of line inside a unified diff hunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    Context,
    Add,
    Remove,
}

/// One line inside a [`DiffHunk`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub content: String,
}

/// One selectable diff hunk inside a [`FileDiff`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    pub id: String,
    pub old_start: usize,
    pub old_lines: usize,
    pub new_start: usize,
    pub new_lines: usize,
    pub lines: Vec<DiffLine>,
}

/// Change kind for a file in a worktree diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileDiffStatus {
    Added,
    Modified,
    Deleted,
}

/// Structured diff for a single file inside a worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    pub path: String,
    pub status: FileDiffStatus,
    pub hunks: Vec<DiffHunk>,
}

/// Change classification for one entry in a checkout review summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeFileKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Conflicted,
}

/// Reason a checkout review entry cannot show line counts or inline hunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeUnavailableReason {
    Binary,
    Oversized,
    UnsupportedText,
    Conflicted,
    MissingOrUnreadable,
}

/// Attribution of a changed path relative to the session's pre-execution baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeAttribution {
    AlreadyChanged,
    ChangedDuringSession,
    OriginUnknown,
}

/// Confirmed checkout identity echoed on [`ServerEvent::SessionChanges`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCheckoutIdentity {
    pub mode: CheckoutMode,
    #[serde(default)]
    pub worktree_id: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub base_oid: Option<String>,
    #[serde(default)]
    pub unborn: bool,
    #[serde(default)]
    pub baseline_known: bool,
}

/// One summary row returned in [`SessionChangesStatus::Summary`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionChangeEntry {
    pub path: String,
    #[serde(default)]
    pub old_path: Option<String>,
    pub kind: ChangeFileKind,
    #[serde(default)]
    pub untracked: bool,
    #[serde(default)]
    pub index_only: bool,
    #[serde(default)]
    pub added_lines: Option<u32>,
    #[serde(default)]
    pub removed_lines: Option<u32>,
    #[serde(default)]
    pub unavailable: Option<ChangeUnavailableReason>,
    pub attribution: ChangeAttribution,
}

/// Payload state returned by [`ServerEvent::SessionChanges`] and [`ServerEvent::BranchChanges`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionChangesStatus {
    Pending {
        #[serde(default)]
        message: Option<String>,
    },
    Unavailable {
        reason: String,
    },
    Summary {
        files: Vec<SessionChangeEntry>,
        #[serde(default)]
        partial: bool,
    },
    Detail {
        file: FileDiff,
        #[serde(default)]
        old_path: Option<String>,
        #[serde(default)]
        index_only: bool,
        attribution: ChangeAttribution,
    },
}

/// The two commits that a branch comparison was made from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionPair {
    pub merge_base_oid: String,
    pub tip_oid: String,
}

/// One local branch of a checkout, by its short name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutBranch {
    pub name: String,
    /// The other worktree that has the branch checked out.
    pub worktree_path: Option<String>,
}

/// What the checkout of a chat is on, and what it can change to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutBranchList {
    pub project: String,
    /// `None` when `HEAD` is detached.
    pub current: Option<String>,
    /// Short commit of a detached `HEAD`.
    pub detached_at: Option<String>,
    pub branches: Vec<CheckoutBranch>,
    /// Whether there are more branches than listed.
    pub partial: bool,
    /// Whether tracked files have uncommitted changes.
    pub dirty: bool,
    /// Why there are no branches to show.
    pub unavailable: Option<String>,
    /// Why this checkout cannot change branches now.
    pub switch_blocked: Option<String>,
    /// Why the chat cannot move to a new worktree.
    pub worktree_blocked: Option<String>,
}

/// What a branch comparison compares, and what else can be chosen. Refs are full names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchComparison {
    /// Absent when the checkout has a detached `HEAD`.
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub base: Option<String>,
    /// Absent when the comparison could not be made.
    #[serde(default)]
    pub revisions: Option<RevisionPair>,
    #[serde(default)]
    pub default_base: Option<String>,
    /// Local branches.
    #[serde(default)]
    pub branches: Vec<String>,
    #[serde(default)]
    pub branches_partial: bool,
}

/// One file of an earlier comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchFileRequest {
    pub path: String,
    pub revisions: RevisionPair,
}

/// Canonical identifier for a GitHub pull request (`owner/repo#number`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PullKey {
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

impl PullKey {
    /// Returns `true` when `segment` is a valid GitHub owner or repository name
    /// (`[A-Za-z0-9._-]`, non-empty, <= 100 chars, not `.` or `..`).
    #[must_use]
    pub fn is_valid_segment(segment: &str) -> bool {
        !segment.is_empty()
            && segment.len() <= 100
            && segment != "."
            && segment != ".."
            && segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    }

    /// Validates this key and returns it normalized (rejecting zero PR numbers
    /// or invalid owner/repo segments).
    #[must_use]
    pub fn validated(&self) -> Option<Self> {
        if self.number == 0
            || !Self::is_valid_segment(&self.owner)
            || !Self::is_valid_segment(&self.repo)
        {
            return None;
        }
        Some(Self {
            owner: self.owner.clone(),
            repo: self.repo.clone(),
            number: self.number,
        })
    }

    /// Builds the canonical GitHub HTTPS pull request URL from validated parts.
    #[must_use]
    pub fn canonical_url(&self) -> String {
        format!(
            "https://github.com/{}/{}/pull/{}",
            self.owner, self.repo, self.number
        )
    }

    /// Returns the case-insensitive identity key `(owner_lower, repo_lower, number)`.
    #[must_use]
    pub fn identity_key(&self) -> (String, String, u64) {
        (
            self.owner.to_ascii_lowercase(),
            self.repo.to_ascii_lowercase(),
            self.number,
        )
    }
}

/// Parses a user-entered pull request reference: either a canonical
/// `https://github.com/<owner>/<repo>/pull/<number>` URL or a positive bare
/// number (`#123` / `123`) when an unambiguous GitHub `origin` is known.
pub fn parse_pull_reference(
    raw: &str,
    origin: Option<(&str, &str)>,
) -> Result<PullKey, &'static str> {
    let input = raw.trim();
    if input.is_empty() {
        return Err("Enter a GitHub pull request URL or PR number.");
    }
    if let Some(rest) = input.strip_prefix("https://github.com/") {
        if rest.contains(['?', '#', '@', '\\']) || rest.chars().any(char::is_whitespace) {
            return Err("Use a canonical https://github.com/<owner>/<repo>/pull/<number> URL.");
        }
        let mut parts = rest.split('/');
        let (Some(owner), Some(repo), Some("pull"), Some(num_str), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return Err("Use a canonical https://github.com/<owner>/<repo>/pull/<number> URL.");
        };
        if !PullKey::is_valid_segment(owner) || !PullKey::is_valid_segment(repo) {
            return Err("Invalid GitHub repository owner or name.");
        }
        if !num_str.bytes().all(|b| b.is_ascii_digit()) {
            return Err("Pull request number must be a positive integer.");
        }
        let number = num_str
            .parse::<u64>()
            .ok()
            .filter(|n| *n >= 1)
            .ok_or("Pull request number must be a positive integer.")?;
        return Ok(PullKey {
            owner: owner.to_string(),
            repo: repo.to_string(),
            number,
        });
    }
    if input.contains("://") || input.contains('@') || input.contains('/') {
        return Err(
            "Only canonical https://github.com/<owner>/<repo>/pull/<number> URLs are accepted.",
        );
    }
    let digits = input.strip_prefix('#').unwrap_or(input);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Enter a canonical GitHub PR URL or a positive PR number (for example #42).");
    }
    let number = digits
        .parse::<u64>()
        .ok()
        .filter(|n| *n >= 1)
        .ok_or("Pull request number must be a positive integer.")?;
    let (owner, repo) =
        origin.ok_or("No GitHub origin remote found for this workspace; enter the full PR URL.")?;
    if !PullKey::is_valid_segment(owner) || !PullKey::is_valid_segment(repo) {
        return Err("Workspace GitHub origin is not valid; enter the full PR URL.");
    }
    Ok(PullKey {
        owner: owner.to_string(),
        repo: repo.to_string(),
        number,
    })
}

/// How a pull request became durably linked to a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullSource {
    Created,
    BranchConfirmed,
    Manual,
}

/// Durable association between a session and a GitHub pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullLink {
    pub key: PullKey,
    pub first_seq: u64,
    pub source: PullSource,
}

/// Pull request lifecycle state reported by GitHub.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullState {
    Draft,
    Open,
    Merged,
    Closed,
}

/// Aggregate CI check state for a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullChecksState {
    Passed,
    Failed,
    Pending,
    Unavailable,
}

/// Sanitized remote metadata cached briefly for a linked pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullMetadata {
    pub title: String,
    pub head_branch: String,
    pub base_branch: String,
    pub state: PullState,
    pub checks: PullChecksState,
    pub checked_at_unix: i64,
    #[serde(default)]
    pub stale: bool,
}

/// Typed outcome for a GitHub PR metadata lookup or branch discovery attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PullLookupOutcome {
    Ok,
    Offline,
    Unauthenticated,
    RateLimited {
        #[serde(default)]
        retry_after_secs: Option<u64>,
    },
    UnsupportedTool,
    Inaccessible,
    Disabled,
    NonGitHub,
}

/// Unlinked branch-matched pull request awaiting explicit user confirmation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullSuggestion {
    pub key: PullKey,
    pub title: String,
    pub head_branch: String,
    pub base_branch: String,
    pub state: PullState,
}

/// One linked pull request returned in [`ServerEvent::SessionPulls`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRecord {
    pub link: PullLink,
    #[serde(default)]
    pub metadata: Option<PullMetadata>,
    #[serde(default)]
    pub outcome: Option<PullLookupOutcome>,
    pub url: String,
}

/// Maximum number of rows requested or returned per review detail page.
pub const MAX_REVIEW_PAGE_SIZE: u32 = 50;

/// Canonical target key for private GitHub review detail and feedback operations.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ReviewTarget {
    pub session_id: String,
    pub account_id: String,
    pub pull: PullKey,
}

impl ReviewTarget {
    /// Returns `Some(self)` when `session_id`, `account_id`, and `pull` are all valid.
    #[must_use]
    pub fn validated(&self) -> Option<Self> {
        let session_id = self.session_id.trim();
        let account_id = self.account_id.trim();
        if session_id.is_empty()
            || session_id.len() > 200
            || account_id.is_empty()
            || account_id.len() > 100
            || session_id != self.session_id
            || account_id != self.account_id
            || account_id.contains(['/', '\\', '\0'])
            || account_id.chars().any(char::is_control)
            || session_id.chars().any(char::is_control)
        {
            return None;
        }
        let pull = self.pull.validated()?;
        Some(Self {
            session_id: self.session_id.clone(),
            account_id: self.account_id.clone(),
            pull,
        })
    }
}

/// Separation role for a GitHub account credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitHubCredentialRole {
    Read,
    Write,
}

/// Sensitive GitHub token input that serializes as a JSON string while redacting
/// its contents in [`std::fmt::Debug`] output.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GitHubTokenInput(String);

impl GitHubTokenInput {
    /// Wraps a raw token string.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Explicitly exposes the raw secret for keychain storage or verification.
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for GitHubTokenInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Whether chats of one GitHub repository may look for pull requests of their branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullDiscoveryPolicy {
    /// Each chat decides, which is off until it does.
    PerChat,
    /// On in every chat that was not turned off.
    On,
    /// Off in every chat, also in those that were turned on.
    Off,
}

/// A stored discovery choice for one GitHub repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoPullDiscovery {
    pub owner: String,
    pub repo: String,
    pub policy: PullDiscoveryPolicy,
}

/// Where new Git worktrees of one workspace are made.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeLocation {
    /// The folder that the user chose, if any.
    #[serde(default)]
    pub configured_root: Option<String>,
    /// The folder in the repository. Absent if the workspace is not in one.
    #[serde(default)]
    pub default_dir: Option<String>,
    /// The folder that the next worktree goes to.
    #[serde(default)]
    pub effective_dir: Option<String>,
    /// Why the chosen folder cannot be used.
    #[serde(default)]
    pub problem: Option<String>,
}

/// Non-secret summary of a configured GitHub account and its capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubAccountSummary {
    pub account_id: String,
    pub label: String,
    pub read_configured: bool,
    #[serde(default)]
    pub read_login: Option<String>,
    #[serde(default)]
    pub read_verified_at_unix: Option<i64>,
    pub write_configured: bool,
    #[serde(default)]
    pub write_login: Option<String>,
    #[serde(default)]
    pub write_verified_at_unix: Option<i64>,
    #[serde(default)]
    pub write_repos: Vec<String>,
    pub identity_matched: bool,
    pub disconnected: bool,
    #[serde(default)]
    pub last_error: Option<String>,
}

/// Read-only GitHub pages opened from chat, independent of session review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PullTabSection {
    Summary,
    Timeline,
    Code,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PullTabPage {
    Summary(Box<PullTabSummary>),
    Timeline(Vec<PullTabEvent>),
    Code(Vec<PullTabFile>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullTabSummary {
    pub title: String,
    pub author: String,
    pub state: String,
    pub updated: String,
    pub base: String,
    pub head: String,
    pub files: u64,
    pub additions: u64,
    pub deletions: u64,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullTabEvent {
    pub author: String,
    pub action: String,
    pub date: String,
    pub text: String,
    pub sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullTabFile {
    pub path: String,
    pub additions: u64,
    pub deletions: u64,
    pub patch: String,
    pub truncated: bool,
}

/// Detail section requested in [`ClientCommand::GetPullReviewDetails`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewSection {
    Checks,
    Discussion,
}

/// Typed failure or degraded state for GitHub review detail and log requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReviewFailureKind {
    Empty,
    Partial,
    Stale,
    RateLimited {
        #[serde(default)]
        retry_after_unix: Option<i64>,
    },
    Unavailable,
    SignedOut,
    PermissionDenied,
    InvalidTarget,
}

/// One annotation attached to a GitHub check run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckAnnotation {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub start_line: Option<u32>,
    #[serde(default)]
    pub end_line: Option<u32>,
    pub level: String,
    #[serde(default)]
    pub title: Option<String>,
    pub message: String,
}

/// Detailed check-run status for a pull request head commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRunDetail {
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub provider: Option<String>,
    pub status: String,
    #[serde(default)]
    pub conclusion: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub annotations: Vec<CheckAnnotation>,
    #[serde(default)]
    pub workflow_name: Option<String>,
    #[serde(default)]
    pub run_id: Option<u64>,
    #[serde(default)]
    pub run_attempt: Option<u32>,
    #[serde(default)]
    pub job_id: Option<u64>,
    #[serde(default)]
    pub failed_step: Option<String>,
    #[serde(default)]
    pub log_available: bool,
    #[serde(default)]
    pub safe_url: Option<String>,
}

/// Legacy commit status entry kept separate from check runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyStatusDetail {
    pub id: u64,
    pub context: String,
    pub state: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub safe_url: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

/// GitHub Actions workflow job that could not be matched to a check run by ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowJobDetail {
    pub run_id: u64,
    pub run_attempt: u32,
    pub job_id: u64,
    pub name: String,
    #[serde(default)]
    pub workflow_name: Option<String>,
    pub status: String,
    #[serde(default)]
    pub conclusion: Option<String>,
    #[serde(default)]
    pub failed_step: Option<String>,
    #[serde(default)]
    pub log_available: bool,
    #[serde(default)]
    pub safe_url: Option<String>,
}

/// One page of checks, legacy statuses, and unmatched Actions jobs for a PR head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChecksPage {
    pub page: u32,
    pub per_page: u32,
    pub has_more: bool,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub check_runs: Vec<CheckRunDetail>,
    #[serde(default)]
    pub legacy_statuses: Vec<LegacyStatusDetail>,
    #[serde(default)]
    pub unmatched_jobs: Vec<WorkflowJobDetail>,
}

/// Outstanding requested reviewer (user or team) on a pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RequestedReviewer {
    User {
        login: String,
        #[serde(default)]
        safe_url: Option<String>,
    },
    Team {
        name: String,
        slug: String,
        #[serde(default)]
        safe_url: Option<String>,
    },
}

/// One submitted review on a pull request (preserving dismissed reviews).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmittedReview {
    pub id: u64,
    pub author: String,
    pub state: String,
    pub body: String,
    #[serde(default)]
    pub submitted_at: Option<String>,
    #[serde(default)]
    pub dismissed: bool,
    #[serde(default)]
    pub safe_url: Option<String>,
}

/// Top-level conversation comment on a pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueComment {
    pub id: u64,
    pub author: String,
    pub body: String,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub safe_url: Option<String>,
}

/// Inline file review comment on a pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewComment {
    pub id: u64,
    #[serde(default)]
    pub in_reply_to_id: Option<u64>,
    pub author: String,
    pub body: String,
    pub path: String,
    #[serde(default)]
    pub line: Option<u32>,
    #[serde(default)]
    pub original_line: Option<u32>,
    #[serde(default)]
    pub outdated: bool,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub safe_url: Option<String>,
}

/// Inline review thread grouping a root comment and its replies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewThread {
    pub root: ReviewComment,
    #[serde(default)]
    pub replies: Vec<ReviewComment>,
}

/// One page of pull request discussion state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscussionPage {
    pub page: u32,
    pub per_page: u32,
    pub has_more: bool,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub requested_reviewers: Vec<RequestedReviewer>,
    #[serde(default)]
    pub reviews: Vec<SubmittedReview>,
    #[serde(default)]
    pub issue_comments: Vec<IssueComment>,
    #[serde(default)]
    pub threads: Vec<ReviewThread>,
}

/// Bounded, sanitized excerpt of a GitHub Actions job log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobLogExcerpt {
    pub run_id: u64,
    pub run_attempt: u32,
    pub job_id: u64,
    pub text: String,
    pub line_count: u32,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub redacted: bool,
}

/// Typed source reference for explicitly selected review feedback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FeedbackSourceId {
    CheckAnnotation {
        check_run_id: u64,
        annotation_index: usize,
    },
    JobLogSlice {
        run_id: u64,
        run_attempt: u32,
        job_id: u64,
        start_line: u32,
        end_line: u32,
    },
    InlineComment {
        comment_id: u64,
    },
    IssueComment {
        comment_id: u64,
    },
    ReviewSummary {
        review_id: u64,
    },
}

/// Caller-bound preview of quoted review feedback ready for explicit submission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedbackPreview {
    pub preview_id: String,
    pub target: ReviewTarget,
    pub head_sha: String,
    pub destination_session_id: String,
    pub destination_backend: BackendKind,
    #[serde(default)]
    pub destination_model: Option<String>,
    pub quoted_text: String,
    #[serde(default)]
    pub source_labels: Vec<String>,
    pub disclosure: String,
    #[serde(default)]
    pub truncated: bool,
    pub expires_at_unix: i64,
}

/// Candidate GitHub remote detected for PR drafting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRemoteOption {
    pub remote_name: String,
    pub owner: String,
    pub repo: String,
}

/// Request parameters for building a local PR draft from session evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullDraftRequest {
    pub session_id: String,
    #[serde(default)]
    pub target_repo: Option<(String, String)>,
    #[serde(default)]
    pub base_branch: Option<String>,
    #[serde(default)]
    pub head_owner: Option<String>,
    #[serde(default)]
    pub head_repo: Option<String>,
    #[serde(default)]
    pub head_branch: Option<String>,
    #[serde(default)]
    pub existing_pull: Option<PullKey>,
}

/// Sanitized local evidence assembled for an editable PR draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullDraftEvidence {
    pub session_id: String,
    #[serde(default)]
    pub target_repo: Option<(String, String)>,
    #[serde(default)]
    pub available_remotes: Vec<PullRemoteOption>,
    #[serde(default)]
    pub base_branch: Option<String>,
    #[serde(default)]
    pub head_owner: Option<String>,
    #[serde(default)]
    pub head_repo: Option<String>,
    #[serde(default)]
    pub head_branch: Option<String>,
    #[serde(default)]
    pub head_sha: Option<String>,
    pub head_published: bool,
    pub is_fork: bool,
    #[serde(default)]
    pub changed_paths: Vec<String>,
    #[serde(default)]
    pub omitted_protected_count: u32,
    pub verification_summary: String,
    pub tests_verified: bool,
    pub suggested_title: String,
    pub suggested_body: String,
    #[serde(default)]
    pub original_title: Option<String>,
    #[serde(default)]
    pub original_body: Option<String>,
    #[serde(default)]
    pub existing_pull: Option<PullKey>,
}

/// Merge method permitted for a pull request merge intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullMergeMethod {
    Merge,
    Squash,
    Rebase,
}

/// Typed, validated intent for one single-use GitHub PR mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PullIntent {
    Create {
        repo_owner: String,
        repo_name: String,
        base_branch: String,
        head_owner: String,
        head_repo: String,
        head_branch: String,
        head_sha: String,
        title: String,
        body: String,
    },
    Update {
        pull: PullKey,
        expected_head_sha: String,
        original_title: String,
        original_body: String,
        new_title: String,
        new_body: String,
    },
    Merge {
        pull: PullKey,
        base_branch: String,
        expected_head_sha: String,
        method: PullMergeMethod,
    },
}

/// Short-lived opaque preview bound to the authenticated caller and exact PR intent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPullPreview {
    pub preview_id: String,
    pub session_id: String,
    pub account_id: String,
    pub intent: PullIntent,
    pub account_login: String,
    pub summary: String,
    pub expires_at_unix: i64,
}

/// Verified outcome of a single-use PR mutation or reconciliation check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PullMutationOutcome {
    Succeeded {
        #[serde(default)]
        pull: Option<PullKey>,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        head_sha: Option<String>,
        #[serde(default)]
        link_error: Option<String>,
        message: String,
    },
    AlreadyExists {
        existing_pull: PullKey,
        url: String,
        message: String,
    },
    PreconditionFailed {
        reason: String,
    },
    Rejected {
        reason: String,
    },
    OutcomeUnknown {
        reason: String,
        target_repo: (String, String),
        #[serde(default)]
        pull: Option<PullKey>,
    },
}

/// Terminal outcome of an agent turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

/// Available token and cost usage recorded for a single turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnUsageSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_micros: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
}

impl TurnUsageSummary {
    /// Returns `true` if any token count or estimated cost is recorded.
    #[must_use]
    pub const fn has_any(&self) -> bool {
        self.input_tokens.is_some()
            || self.cached_tokens.is_some()
            || self.output_tokens.is_some()
            || self.cost_micros.is_some()
    }

    /// Returns input plus output tokens, or `None` when neither was reported.
    ///
    /// Every backend reports `input_tokens` including `cached_tokens`.
    #[must_use]
    pub fn total_tokens(&self) -> Option<u64> {
        match (self.input_tokens, self.output_tokens) {
            (None, None) => None,
            (input, output) => Some(input.unwrap_or(0).saturating_add(output.unwrap_or(0))),
        }
    }
}

/// Category of an executed verification check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnCheckKind {
    Build,
    Lint,
    Test,
    Other,
}

/// Recorded execution result of a verification check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnCheckOutcome {
    Passed,
    Failed,
    /// Started during the turn but did not finish (cancelled or interrupted).
    Aborted,
    /// Part of a failed command chain that does not reveal which of its checks failed.
    Inconclusive,
}

/// Execution source that produced a verification check record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnCheckSource {
    Shell,
    Hook,
    Lsp,
}

/// Derived summary status for a verification category (`Build`, `Lint`, `Test`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnCategoryStatus {
    Passed,
    PassedStale,
    Failed,
    Aborted,
    Inconclusive,
    Unrun,
}

/// One recorded verification check executed during a turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckEntry {
    pub kind: TurnCheckKind,
    pub outcome: TurnCheckOutcome,
    pub source: TurnCheckSource,
    /// Redacted short label (e.g. `"cargo test -p zeal-core"` or `"on_stop: clippy"`).
    pub label: String,
    /// `true` if a file edit ran after this check completed without re-running it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
}

/// One changed file included in a [`TurnChangesSummary`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnChangedFile {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub kind: ChangeFileKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_lines: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_lines: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<ChangeUnavailableReason>,
}

/// Scope of file changes reported in a [`TurnChangesSummary`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TurnChangesScope {
    /// Exact delta from this turn's pre-turn shadow checkpoint.
    TurnDelta,
    /// Fallback when checkpoints were disabled/unavailable: checkout entries changed during session.
    SessionCheckout,
    /// Diff could not be computed (e.g. crash recovery, non-Git with checkpoints disabled, timeout).
    Unavailable { reason: String },
}

/// File change summary for a single turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnChangesSummary {
    pub scope: TurnChangesScope,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<TurnChangedFile>,
    #[serde(default)]
    pub total_files: u32,
    #[serde(default)]
    pub total_added: u32,
    #[serde(default)]
    pub total_removed: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

impl TurnChangesSummary {
    /// Returns an empty `TurnDelta` change summary.
    #[must_use]
    pub const fn empty_turn_delta() -> Self {
        Self {
            scope: TurnChangesScope::TurnDelta,
            files: Vec::new(),
            total_files: 0,
            total_added: 0,
            total_removed: 0,
            partial: false,
        }
    }

    /// Returns an `Unavailable` change summary with the given redacted reason.
    #[must_use]
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            scope: TurnChangesScope::Unavailable {
                reason: reason.into(),
            },
            files: Vec::new(),
            total_files: 0,
            total_added: 0,
            total_removed: 0,
            partial: false,
        }
    }
}

/// Provenance of a pull request reference attached to a [`TurnSummary`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnPullRequestSource {
    /// Durable session PR link or validated structured GitHub tool creation result.
    Linked,
    /// Validated canonical GitHub PR URL observed in executed shell/tool output.
    ObservedInToolOutput,
}

/// Validated GitHub pull request reference associated with a turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnPullRequestRef {
    pub owner: String,
    pub repo: String,
    pub number: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    pub source: TurnPullRequestSource,
}

impl TurnPullRequestRef {
    /// Builds the canonical GitHub HTTPS pull request URL from validated fields.
    #[must_use]
    pub fn url(&self) -> String {
        format!(
            "https://github.com/{}/{}/pull/{}",
            self.owner, self.repo, self.number
        )
    }

    /// Returns the case-insensitive identity key `(owner_lower, repo_lower, number)`.
    #[must_use]
    pub fn identity_key(&self) -> (String, String, u64) {
        (
            self.owner.to_ascii_lowercase(),
            self.repo.to_ascii_lowercase(),
            self.number,
        )
    }

    /// Validates owner, repo, and positive PR number.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.number >= 1
            && PullKey::is_valid_segment(&self.owner)
            && PullKey::is_valid_segment(&self.repo)
    }
}

/// End-of-turn summary with execution-verified changes, checks, timing, usage, checkpoints, and PRs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnSummary {
    /// Sequence number of the `UserMessage` that initiated this turn.
    pub turn_seq: u64,
    pub outcome: TurnOutcome,
    /// Short redacted failure/interruption reason when `outcome` is `Failed` or `Interrupted`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Monotonic elapsed duration in milliseconds (`None` on crash-recovered turns).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    #[serde(default)]
    pub usage: TurnUsageSummary,
    /// Number of non-read/non-search tool calls attempted during the turn.
    #[serde(default)]
    pub mutating_tool_calls: u32,
    pub changes: TurnChangesSummary,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<TurnCheckEntry>,
    /// Pre-turn checkpoint ID (`CheckpointKind::Turn`), if captured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<String>,
    /// Pre-shell checkpoint IDs taken during this turn, if any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pre_shell_checkpoint_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_failed: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pull_requests: Vec<TurnPullRequestRef>,
    /// Provider-reported model IDs used during this turn in order of first use (cap 8).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
}

impl TurnSummary {
    /// Returns `true` when this turn performed meaningful coding work (file edits,
    /// verification checks, PR activity, or mutating tool calls) and warrants a
    /// structured summary rather than a lightweight chat footer.
    #[must_use]
    pub fn is_meaningful_coding_turn(&self) -> bool {
        !self.changes.files.is_empty()
            || self.changes.total_files > 0
            || !self.checks.is_empty()
            || !self.pull_requests.is_empty()
            || self.mutating_tool_calls > 0
    }

    /// Returns `true` if any recorded verification check failed.
    #[must_use]
    pub fn has_failed_checks(&self) -> bool {
        self.checks
            .iter()
            .any(|c| c.outcome == TurnCheckOutcome::Failed)
    }

    /// Returns `true` when clients should expand the coding turn summary by default.
    #[must_use]
    pub fn should_auto_expand(&self) -> bool {
        self.is_meaningful_coding_turn()
            && (self.outcome != TurnOutcome::Completed || self.has_failed_checks())
    }

    /// Derives the aggregate status for a verification category (`Build`, `Lint`, `Test`).
    ///
    /// Rules:
    /// - If no check of `kind` ran, returns [`TurnCategoryStatus::Unrun`].
    /// - Otherwise, inspects entries of `kind` in execution order: the latest entry determines
    ///   the current state, except that an earlier `Failed` entry is only cleared by a later
    ///   `Passed` entry (a later `Aborted` entry does not clear a prior failure, and `Aborted`
    ///   is never treated as `Passed`).
    #[must_use]
    pub fn category_status(&self, kind: TurnCheckKind) -> TurnCategoryStatus {
        let mut status = TurnCategoryStatus::Unrun;
        for entry in self.checks.iter().filter(|c| c.kind == kind) {
            status = match entry.outcome {
                TurnCheckOutcome::Passed => {
                    if entry.stale {
                        TurnCategoryStatus::PassedStale
                    } else {
                        TurnCategoryStatus::Passed
                    }
                }
                TurnCheckOutcome::Failed => TurnCategoryStatus::Failed,
                // Neither outcome clears an earlier failure.
                TurnCheckOutcome::Aborted | TurnCheckOutcome::Inconclusive
                    if status == TurnCategoryStatus::Failed =>
                {
                    TurnCategoryStatus::Failed
                }
                TurnCheckOutcome::Aborted => TurnCategoryStatus::Aborted,
                TurnCheckOutcome::Inconclusive => TurnCategoryStatus::Inconclusive,
            };
        }
        status
    }
}

/// OS-level process sandboxing mode for shells and external CLIs (D20).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxMode {
    Off,
    #[default]
    WorkspaceWrite,
    ReadOnly,
}

/// Runtime health and rate-limit status for an agent backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProviderHealthStatus {
    Ready,
    /// CLI executable was located locally, but authentication was not verified
    /// (health checks do not perform billable requests).
    ExecutableFound {
        detail: String,
    },
    RateLimited {
        reset_at_unix: Option<i64>,
    },
    Unavailable {
        reason: String,
    },
}

/// Authentication method reported by an external CLI provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliAuthMethod {
    Subscription,
    ApiKey,
    Other,
}

/// Sign-in state for an external CLI provider (`claude` or `codex`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CliSignIn {
    SignedIn { method: CliAuthMethod },
    SignedOut,
    Expired,
    Unknown,
}

impl CliSignIn {
    /// Words every client shows for this state.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::SignedIn {
                method: CliAuthMethod::Subscription,
            } => "Signed in with subscription",
            Self::SignedIn {
                method: CliAuthMethod::ApiKey,
            } => "Uses an API key",
            Self::SignedIn {
                method: CliAuthMethod::Other,
            } => "Signed in",
            Self::SignedOut => "Signed out",
            Self::Expired => "Sign-in needed again",
            Self::Unknown => "Sign-in not verified",
        }
    }
}

/// Interactive login flow method for an external CLI provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderLoginMethod {
    Browser,
    DeviceCode,
}

/// Action being executed by a provider login task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderLoginAction {
    SignIn,
    SignOut,
    Install,
    Update,
}

impl ProviderLoginAction {
    /// Whether the flow installs or updates the CLI rather than changing its sign-in.
    #[must_use]
    pub const fn is_setup(self) -> bool {
        matches!(self, Self::Install | Self::Update)
    }
}

/// Whether a provider CLI is installed and current.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliInstallState {
    Missing,
    /// The CLI reports a version but rejects an interface Zeal needs.
    Incompatible,
    UpdateAvailable,
    Current,
    /// Installed, but not compared with the newest release.
    Unknown,
}

impl CliInstallState {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Missing => "Not installed",
            Self::Incompatible => "Too old to work with Zeal",
            Self::UpdateAvailable => "Update available",
            Self::Current => "Up to date",
            Self::Unknown => "Not checked for updates",
        }
    }

    /// Whether the user has to act before the CLI is installed and current.
    #[must_use]
    pub const fn needs_action(self) -> bool {
        matches!(
            self,
            Self::Missing | Self::Incompatible | Self::UpdateAvailable
        )
    }
}

/// The install state of a provider CLI and the action Zeal proposes for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliSetup {
    pub state: CliInstallState,
    /// Newest version the npm registry reported after the user asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    /// Command to show and copy. Core never executes text sent by a client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Zeal can run the action itself when the user asks.
    #[serde(default)]
    pub runnable: bool,
    /// Official installation instructions.
    pub docs_url: String,
    /// The last update check did not get an answer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub check_failed: bool,
}

/// Coarse failure classification for a provider login flow.
/// Never carries raw CLI output, OAuth URLs, or device codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderLoginFailure {
    NotInstalled,
    Unsupported,
    TimedOut,
    CliFailed,
}

/// Lifecycle phase of an external CLI provider sign-in or sign-out flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum ProviderLoginPhase {
    Starting,
    /// `prompt_ready`: the initiating client can fetch a URL. False for Claude, which opens the browser itself.
    WaitingForBrowser {
        prompt_ready: bool,
    },
    WaitingForDeviceCode,
    Checking,
    Succeeded,
    /// The CLI finished but its status could not be confirmed.
    Unconfirmed,
    Cancelled,
    Failed {
        reason: ProviderLoginFailure,
    },
}

/// Public, non-sensitive status snapshot of a provider sign-in or sign-out flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderLoginStatus {
    pub login_id: String,
    pub backend: BackendKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub action: ProviderLoginAction,
    pub method: ProviderLoginMethod,
    pub phase: ProviderLoginPhase,
    pub terminal_command: String,
}

/// Status of one named external CLI account under `[accounts.<backend>]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliAccount {
    pub name: String,
    pub dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<CliSignIn>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sign_in_checking: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limited_until: Option<i64>,
}

/// Reported status of an account's rate-limit or quota readout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderQuotaStatus {
    /// Fresh quota windows reported by the provider's status interface.
    Reported,
    /// Previously reported for this account; the latest refresh failed or expired.
    Stale,
    /// Provider does not report quota windows or no windows were returned.
    Unavailable,
}

/// One reported quota/usage window for a provider account (e.g. Session or Week).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderQuotaWindow {
    /// Short window label (e.g. `"Session"`, `"Week"`).
    pub label: String,
    /// Percentage used (`0..=100`).
    pub used_percent: u8,
    /// Optional window duration in minutes when reported by the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_minutes: Option<u32>,
    /// Optional Unix timestamp (seconds) when the window resets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at_unix: Option<i64>,
}

/// Non-sensitive summary of a reported provider account.
///
/// Raw emails and credentials never cross the wire; `masked_identity` is masked
/// before leaving the CLI probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderAccountInfo {
    /// Masked account identifier (e.g. `"p•••@example.test"` or `"API key"`).
    pub masked_identity: String,
    /// Single uppercase character for the compact avatar monogram.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_initial: Option<char>,
    /// Deterministic palette index (`0..8`) for the compact avatar.
    #[serde(default)]
    pub avatar_tone: u8,
    /// Authentication method for this account.
    pub auth_method: CliAuthMethod,
    /// Known plan or subscription tier reported by the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Whether this account is currently active for the provider.
    #[serde(default)]
    pub in_use: bool,
    /// Freshness / availability of `quota_windows`.
    pub quota_status: ProviderQuotaStatus,
    /// Reported quota windows (empty when unavailable).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quota_windows: Vec<ProviderQuotaWindow>,
    /// Unix timestamp (seconds) when quota data was last successfully reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_updated_at_unix: Option<i64>,
}

/// Health snapshot for one agent backend (or ACP preset).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderHealthEntry {
    pub backend: BackendKind,
    #[serde(default)]
    pub acp_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_provider: Option<LlmProviderKind>,
    /// Optional non-sensitive context (e.g. credential source or executable path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub status: ProviderHealthStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<CliSignIn>,
    /// Version the CLI reported, for example `2.1.358`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_version: Option<String>,
    /// A sign-in status check for this CLI, or an API model-list request, is still running.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sign_in_checking: bool,
    /// Set for Claude Code and Codex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<CliSetup>,
    /// Reported accounts for this provider (empty when signed out or unreported).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<ProviderAccountInfo>,
    /// Named accounts configured under `[accounts.claude]` or `[accounts.codex]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub named_accounts: Vec<CliAccount>,
    pub last_checked_at: i64,
}

/// One model that a provider's CLI or model-list API lists, with the provider's own strings unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvertisedModel {
    /// The value to send to the provider.
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub description: String,
    /// The provider's recommended model. The user's CLI may be set to another one.
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub reasoning_efforts: Vec<String>,
    #[serde(default)]
    pub default_reasoning_effort: Option<String>,
    #[serde(default)]
    pub input_modalities: Vec<String>,
    /// Input context limit, only where the provider reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_tokens: Option<u64>,
}

/// What is known about the models of a provider's active account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ModelCatalog {
    Live {
        models: Vec<AdvertisedModel>,
    },
    /// Listed earlier for this account. The last refresh failed or the sign-in expired.
    Stale {
        models: Vec<AdvertisedModel>,
    },
    Empty,
    /// The CLI or API endpoint cannot list models.
    Unsupported,
    Failed,
}

/// Discovered model catalog for one provider backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderModels {
    pub backend: BackendKind,
    /// Set only for `Native`: the API connection that listed these models.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_provider: Option<LlmProviderKind>,
    /// Named account folder string, or `None` for the default account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub catalog: ModelCatalog,
}

/// Availability of an external CLI or ACP backend detected on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendAvailability {
    pub backend: BackendKind,
    #[serde(default)]
    pub acp_agent: Option<String>,
    pub available: bool,
}

/// What the sandbox of the daemon's system can enforce.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SandboxSupport {
    pub process_tree_kill: bool,
    pub resource_quotas: bool,
    pub fs_write_isolation: bool,
    pub network_block: bool,
    pub network_allowlist: bool,
    pub syscall_filter: bool,
    /// Only looked up if the settings ask for a container, which takes a while.
    pub app_container: bool,
}

/// Source of a context item pinned to a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PinSource {
    File { path: String },
    Text { content: String },
}

/// One context item pinned to a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedItem {
    pub id: String,
    pub source: PinSource,
}

/// Visibility scope of a persisted memory entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
    Global,
    Workspace,
}

/// Trust provenance recorded when a memory entry is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryProvenance {
    User,
    VerifiedTurn,
    ExternalTainted,
}

/// Mutation kind reported by [`ServerEvent::MemoryChanged`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryChange {
    Saved,
    Approved,
    Deleted,
}

/// Persisted memory entry returned to clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub id: String,
    pub scope: MemoryScope,
    pub content: String,
    pub provenance: MemoryProvenance,
    pub approved: bool,
    pub source_session_id: Option<String>,
    pub updated_at: i64,
}

/// Aggregated usage totals for one backend/provider/model group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageRow {
    pub backend: BackendKind,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub turns: u64,
    pub incomplete_turns: u64,
    /// A turn or a compaction lacks a report, so the totals are a lower limit.
    pub has_gaps: bool,
    pub input_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cost_micros: Option<u64>,
}

/// Summary of one context attachment resolved for a prompt or side question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachedItem {
    pub label: String,
    pub bytes: u64,
    pub truncated: bool,
    pub error: Option<String>,
}

/// Scope where an MCP server, plugin, or skill is defined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionScope {
    Global,
    Plugin,
    Project,
}

/// Runtime lifecycle state of a configured MCP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpServerState {
    Stopped,
    Starting,
    Ready,
    Failed,
    Untrusted,
    Disabled,
}

/// Non-secret metadata describing a configured MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerInfo {
    pub name: String,
    pub scope: ExtensionScope,
    /// Program name or host only; never arguments or credentials.
    pub target: String,
    pub state: McpServerState,
    pub tools: Vec<String>,
    pub variables: Vec<String>,
    pub detail: Option<String>,
}

/// Metadata describing a built-in or user-installed plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginInfo {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub mentions: Vec<String>,
    pub error: Option<String>,
}

/// Source category for a projected plugin or MCP connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionSourceKind {
    BuiltinPreset,
    InstalledPlugin,
    GlobalMcp,
    ProjectMcp,
    InvalidPlugin,
}

/// Stable scoped identifier for a connection entry.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ConnectionKey {
    pub source: ConnectionSourceKind,
    pub id: String,
}

/// Saved membership group for a connection entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionMembership {
    Connected,
    Available,
    Workspace,
    NeedsAttention,
}

/// Runtime or validation health status for a connection entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionHealth {
    Ready,
    Starting,
    Idle,
    NeedsSetup,
    Failed,
    Restricted,
    Invalid,
}

/// Access scope hint derived from server configuration without probing the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionAccessHint {
    ReadOnly,
    LocalProcess,
    RemoteEndpoint,
}

/// Action eligible on a projected connection entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionAction {
    Connect,
    Disconnect,
    RemoveGlobalServer,
    Restart,
    InspectTrust,
}

/// Kind of external credential or environment reference declared by a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionRequirementKind {
    Secret,
    Env,
}

/// Non-secret setup requirement declared by a plugin or MCP server definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionRequirement {
    pub kind: ConnectionRequirementKind,
    pub name: String,
    pub setup_command: Option<String>,
}

/// Outcome of checking whether a declared prerequisite is available.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionRequirementStatus {
    Present,
    Missing,
    Unavailable,
}

/// Result of an explicit prerequisite check without exposing secret values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionPrerequisiteCheck {
    pub requirement: ConnectionRequirement,
    pub status: ConnectionRequirementStatus,
    pub detail: Option<String>,
}

/// Bounded, redacted projection of a plugin or MCP server for hub and Settings views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionEntry {
    pub key: ConnectionKey,
    pub name: String,
    pub source: ConnectionSourceKind,
    pub scope: ExtensionScope,
    pub membership: ConnectionMembership,
    pub health: ConnectionHealth,
    pub access: ConnectionAccessHint,
    pub purpose: Option<String>,
    pub target: Option<String>,
    pub mentions: Vec<String>,
    pub example_mentions: Vec<String>,
    pub tools: Vec<String>,
    pub tools_discovered: bool,
    pub requirements: Vec<ConnectionRequirement>,
    pub actions: Vec<ConnectionAction>,
    pub detail: Option<String>,
    pub server_name: Option<String>,
}

/// Typed mutation targeting a single global plugin or standalone MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConnectionMutation {
    EnablePlugin { id: String },
    DisablePlugin { id: String },
    RemoveGlobalMcp { name: String },
}

/// Activation state of a discovered `SKILL.md` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillState {
    Active,
    Disabled,
    Shadowed,
    Untrusted,
    Invalid,
}

/// Metadata describing a discovered skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    pub scope: ExtensionScope,
    pub path: String,
    pub bytes: u64,
    pub state: SkillState,
    pub detail: Option<String>,
}

/// One entry returned by [`ServerEvent::WorkspaceFileList`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFileEntry {
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: Option<u64>,
}

/// Kind of recorded local developer activity event (§10.4, §11.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    SkillCall,
    SubagentCall,
    McpCall,
}

impl ActivityKind {
    /// Returns the stable lowercase string identifier stored in SQLite.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SkillCall => "skill_call",
            Self::SubagentCall => "subagent_call",
            Self::McpCall => "mcp_call",
        }
    }
}

/// One local-day bucket in the 90-day developer activity heatmap (§10.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyActivityBucket {
    pub day: String,
    pub total_tokens: u64,
    pub turn_count: u64,
    pub session_count: u32,
    pub top_backend: Option<String>,
    pub intensity: u8,
}

/// Named counter entry used for top skills / top MCP targets in [`ProfileStats`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedCount {
    pub name: String,
    pub count: u64,
}

/// Local-first developer activity and token usage summary (§10.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileStats {
    /// Lookback window of these numbers in days (`0` means all time). It can be shorter than
    /// the requested one.
    pub days: u32,
    pub total_tokens: u64,
    pub total_turns: u64,
    #[serde(default)]
    pub total_cost_micros: Option<u64>,
    pub streak_days: u32,
    pub daily_heatmap: Vec<DailyActivityBucket>,
    pub by_backend: Vec<UsageRow>,
    #[serde(default)]
    pub by_model: Vec<UsageRow>,
    pub skill_calls: u64,
    pub subagent_calls: u64,
    pub mcp_calls: u64,
    pub top_skills: Vec<NamedCount>,
    pub top_mcp: Vec<NamedCount>,
}

/// One redacted row from the `permission_audit` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditLogEntry {
    pub id: String,
    pub session_id: String,
    pub backend: String,
    pub tool_name: String,
    pub args_json: String,
    pub decision: PermissionDecision,
    pub rule_matched: String,
    pub decided_by: String,
    pub created_at: i64,
}

/// Disk footprint breakdown for Zeal state and workspace worktrees.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskUsageReport {
    pub db_bytes: u64,
    pub shadow_bytes: u64,
    pub worktree_count: u32,
}

/// One worktree intentionally kept during orphan cleanup, with the reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptWorktree {
    pub worktree_id: String,
    pub path: String,
    pub reason: String,
}

/// Where an LLM provider API key is currently resolved from (never the key itself).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeySource {
    None,
    Environment,
    Keychain,
}

/// Non-secret availability status of one LLM provider's API key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderKeyStatus {
    pub provider: LlmProviderKind,
    pub source: ApiKeySource,
}

/// Sensitive text value that serializes transparently on the wire while
/// redacting its contents in [`std::fmt::Debug`] output.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretText(String);

impl SecretText {
    /// Creates a new [`SecretText`] from any string-like value.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Explicitly returns the underlying text.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Consumes the wrapper and returns the underlying `String`.
    #[must_use]
    pub fn into_inner(self) -> String {
        self.0
    }

    /// Returns the byte length of the underlying text.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Returns `true` when the underlying text is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<String> for SecretText {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for SecretText {
    fn from(value: &str) -> Self {
        Self(value.to_string())
    }
}

impl std::fmt::Debug for SecretText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Mouse event kind sent to the managed browser during user takeover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserMouseKind {
    Move,
    Down,
    Up,
}

/// Non-character navigation/editing key sent to the managed browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserKey {
    Enter,
    Tab,
    Escape,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    SelectAll,
}

/// Interactive user input forwarded to the managed browser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrowserInput {
    Mouse {
        kind: BrowserMouseKind,
        x: i32,
        y: i32,
        /// Click count for presses/releases; non-zero on a `Move` means the button is held (drag).
        click_count: u8,
        /// Size of the frame that the point was taken from.
        page: (u32, u32),
    },
    Wheel {
        x: i32,
        y: i32,
        dy: i32,
        /// Size of the frame that the point was taken from.
        page: (u32, u32),
    },
    Text {
        text: SecretText,
    },
    Key {
        key: BrowserKey,
        shift: bool,
    },
    Back,
    Forward,
    Reload,
}

/// Category of a browser page diagnostic entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserLogKind {
    Console,
    Exception,
    Request,
}

/// One console, exception, or failed network entry from a managed browser page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserLogEntry {
    pub seq: u64,
    pub kind: BrowserLogKind,
    pub level: String,
    pub text: String,
    pub url: String,
    pub status: Option<u16>,
}

/// Lifecycle phase of a session's managed browser page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserPhase {
    Starting,
    Ready,
    Loading,
    Closed,
    Failed,
}

/// One installed Chromium-based browser detected on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedBrowser {
    pub name: String,
    pub path: String,
}

/// One trusted interactive shell detected on this machine for Settings -> Terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedShell {
    /// Stable identifier saved in `[terminal] shell` (e.g. `"pwsh"`, `"powershell"`, `"cmd"`).
    pub id: String,
    /// Human-readable display label (e.g. `"PowerShell 7"`, `"Windows PowerShell"`).
    pub label: String,
    /// Resolved trusted executable path on disk.
    pub path: String,
}

/// One page of a workspace's browsing history. Only the origin is kept: a path, query or
/// fragment can hold a token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserHistoryEntry {
    pub id: i64,
    pub origin: SecretText,
    pub title: SecretText,
    /// Seconds since the Unix epoch.
    pub visited_at: i64,
}

/// Commands sent from a client (TUI, GUI, CLI, or test harness) to `zeal-daemon`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientCommand {
    CreateSession {
        workspace_root: String,
        title: Option<String>,
        #[serde(default)]
        backend: Option<BackendKind>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        autonomy_mode: Option<AutonomyMode>,
        #[serde(default)]
        acp_agent: Option<String>,
        #[serde(default)]
        reasoning_effort: Option<String>,
        /// Named CLI account folder, or `None` for the default account (privileged when given).
        #[serde(default)]
        account: Option<String>,
    },
    ListSessions,
    RenameSession {
        session_id: String,
        title: String,
    },
    PinSession {
        session_id: String,
        pinned: bool,
    },
    ArchiveSession {
        session_id: String,
        archived: bool,
    },
    MoveSessionWorkspace {
        session_id: String,
        workspace_root: String,
    },
    DeleteSession {
        session_id: String,
    },
    SubscribeSession {
        session_id: String,
        last_seen_seq: u64,
    },
    SendMessage {
        session_id: String,
        content: String,
    },
    CancelTurn {
        session_id: String,
    },
    /// Re-runs the latest failed or interrupted turn at `turn_seq` without
    /// appending a duplicate `UserMessage` event.
    RetryTurn {
        session_id: String,
        turn_seq: u64,
    },
    ApprovePermission {
        request_id: String,
        #[serde(default)]
        scope: PermissionScope,
    },
    DenyPermission {
        request_id: String,
        reason: Option<String>,
    },
    SetAutonomyMode {
        session_id: String,
        mode: AutonomyMode,
    },
    SetSessionBackend {
        session_id: String,
        backend: BackendKind,
        model: Option<String>,
        #[serde(default)]
        acp_agent: Option<String>,
        #[serde(default)]
        reasoning_effort: Option<String>,
    },
    CreateWorktree {
        session_id: String,
        #[serde(default)]
        label: Option<String>,
        /// Local branch to start from instead of `HEAD` (privileged when given).
        #[serde(default)]
        base: Option<String>,
    },
    /// Lists the local branches of the chat's checkout. Reads local Git data only.
    ListCheckoutBranches {
        session_id: String,
    },
    /// Switches the chat's local checkout. Refused when work could be lost.
    SwitchCheckoutBranch {
        session_id: String,
        branch: String,
    },
    ListWorktrees {
        session_id: String,
    },
    GetWorktreeDiff {
        worktree_id: String,
    },
    /// Queries read-only Git changes for `session_id`'s confirmed checkout.
    GetSessionChanges {
        session_id: String,
        generation: u64,
        #[serde(default)]
        path: Option<String>,
    },
    /// Compares committed work of a branch with its base. Reads local Git data only.
    GetBranchChanges {
        session_id: String,
        generation: u64,
        /// Full ref. The branch of the checkout when absent.
        #[serde(default)]
        branch: Option<String>,
        /// Full ref. The default branch when absent.
        #[serde(default)]
        base: Option<String>,
        /// Asks for the hunks of one file. `branch` and `base` are then ignored.
        #[serde(default)]
        file: Option<BranchFileRequest>,
    },
    /// Links or unlinks a validated GitHub pull request on a session.
    SetSessionPull {
        session_id: String,
        key: PullKey,
        linked: bool,
        #[serde(default)]
        source: Option<PullSource>,
    },
    /// Queries durable PR links and optional cached/discovered GitHub metadata.
    GetSessionPulls {
        session_id: String,
        generation: u64,
        #[serde(default)]
        refresh: bool,
    },
    /// Sets per-session opt-in consent for read-only GitHub branch discovery.
    SetPullDiscovery {
        session_id: String,
        enabled: bool,
    },
    /// Lists non-secret summaries of configured GitHub accounts.
    GetGitHubAccounts,
    /// Reads where worktrees go and the stored discovery choices. Stays on this computer.
    GetGitPreferences {
        workspace_root: String,
    },
    /// Stores the discovery choice for one GitHub repository.
    SetRepoPullDiscovery {
        owner: String,
        repo: String,
        policy: PullDiscoveryPolicy,
    },
    /// Configures and verifies a read or write credential for a GitHub account.
    ConfigureGitHubAccount {
        account_id: String,
        #[serde(default)]
        label: Option<String>,
        role: GitHubCredentialRole,
        token: GitHubTokenInput,
    },
    /// Updates the explicit repository allowlist authorized for writes by `account_id`.
    SetGitHubWriteRepos {
        account_id: String,
        repos: Vec<String>,
    },
    /// Forgets one credential role or the entire GitHub account.
    ForgetGitHubAccount {
        account_id: String,
        #[serde(default)]
        role: Option<GitHubCredentialRole>,
    },
    /// Explicit read-only navigation. Does not associate a pull with a session.
    GetPullTab {
        request_id: u64,
        pull: PullKey,
        section: PullTabSection,
    },
    /// Fetches a requester-only page of checks or discussion details for a PR head.
    GetPullReviewDetails {
        request_id: u64,
        generation: u64,
        target: ReviewTarget,
        section: ReviewSection,
        page: u32,
        per_page: u32,
    },
    /// Fetches a bounded, redacted Actions job log excerpt on demand.
    GetPullJobLogExcerpt {
        request_id: u64,
        generation: u64,
        target: ReviewTarget,
        head_sha: String,
        run_id: u64,
        run_attempt: u32,
        job_id: u64,
    },
    /// Builds a caller-bound preview of explicitly selected review feedback.
    PreviewReviewFeedback {
        request_id: u64,
        target: ReviewTarget,
        head_sha: String,
        sources: Vec<FeedbackSourceId>,
    },
    /// Submits a previously previewed review feedback excerpt to its destination session.
    SendReviewFeedback {
        preview_id: String,
    },
    /// Builds an editable local PR draft from recorded session evidence.
    BuildPullDraft {
        request_id: u64,
        session_id: String,
        #[serde(default)]
        target_repo: Option<Box<(String, String)>>,
        #[serde(default)]
        base_branch: Option<String>,
        #[serde(default)]
        head_owner: Option<String>,
        #[serde(default)]
        head_repo: Option<String>,
        #[serde(default)]
        head_branch: Option<String>,
        #[serde(default)]
        existing_pull: Option<Box<PullKey>>,
    },
    /// Validates a typed PR mutation intent and issues a short-lived preview ID.
    PreparePullMutation {
        request_id: u64,
        session_id: String,
        account_id: String,
        intent: Box<PullIntent>,
    },
    /// Cancels and invalidates a pending PR mutation preview.
    CancelPullMutation {
        preview_id: String,
    },
    /// Consumes and executes a single-use PR mutation preview.
    ConfirmPullMutation {
        preview_id: String,
    },
    /// Reconciles remote state after an ambiguous PR mutation outcome.
    ReconcilePullMutation {
        request_id: u64,
        session_id: String,
        account_id: String,
        target_repo: Box<(String, String)>,
        #[serde(default)]
        pull: Option<Box<PullKey>>,
        #[serde(default)]
        base_branch: Option<String>,
        #[serde(default)]
        head_owner: Option<String>,
        #[serde(default)]
        head_repo: Option<String>,
        #[serde(default)]
        head_branch: Option<String>,
    },
    /// Reads a bounded page of retained output for a recorded tool call.
    GetToolCallOutput {
        session_id: String,
        call_id: String,
        #[serde(default)]
        offset_bytes: u64,
        #[serde(default)]
        max_bytes: u32,
    },
    ApplyWorktreeHunks {
        worktree_id: String,
        selected_hunk_ids: Vec<String>,
    },
    RemoveWorktree {
        worktree_id: String,
        #[serde(default)]
        force: bool,
    },
    /// Reports the trust state and file contents of a workspace.
    GetWorkspaceTrust {
        workspace: WorkspaceRef,
    },
    /// Trusts exactly the project configuration whose hash the user reviewed.
    TrustWorkspace {
        workspace: WorkspaceRef,
        bundle_sha256: String,
    },
    RevokeWorkspaceTrust {
        workspace: WorkspaceRef,
    },
    /// Replays a session from its first live event, ignoring what this client
    /// already received. Used after a rewind and when switching sessions.
    ResyncSession {
        session_id: String,
    },
    ListCheckpoints {
        session_id: String,
    },
    RestoreCheckpoint {
        session_id: String,
        checkpoint_id: String,
    },
    UpdateSettings {
        raw_toml: SecretText,
        #[serde(default)]
        expected_sha256: Option<String>,
    },
    SwitchBackend {
        session_id: String,
        target_backend: BackendKind,
        #[serde(default)]
        target_model: Option<String>,
        #[serde(default)]
        target_acp_agent: Option<String>,
        #[serde(default)]
        target_reasoning_effort: Option<String>,
        #[serde(default)]
        reason: Option<String>,
        /// Account the chat continues on: a named account folder, or `None` for the default.
        #[serde(default)]
        target_account: Option<String>,
    },
    CheckProviderHealth,
    CompactSession {
        session_id: String,
    },
    PinContext {
        session_id: String,
        source: PinSource,
    },
    UnpinContext {
        session_id: String,
        pin_id: String,
    },
    SaveMemory {
        session_id: String,
        scope: MemoryScope,
        content: String,
    },
    ApproveMemory {
        session_id: String,
        memory_id: String,
    },
    DeleteMemory {
        session_id: String,
        memory_id: String,
    },
    ListPins {
        session_id: String,
    },
    ListMemories {
        session_id: String,
        #[serde(default)]
        query: Option<String>,
    },
    GetUsage {
        #[serde(default)]
        session_id: Option<String>,
        days: u32,
    },
    /// Like `SendMessage`, but resolves `@` mentions typed by a human UI caller.
    SendPrompt {
        session_id: String,
        content: String,
    },
    /// Sends a one-shot side chat question without touching the main context.
    SendSideChatMessage {
        session_id: String,
        content: String,
        #[serde(default)]
        fresh: bool,
        #[serde(default)]
        thread_id: Option<String>,
        #[serde(default)]
        quote: Option<String>,
        #[serde(default)]
        target: Option<SideChatTarget>,
    },
    /// Promotes a side chat exchange into the next main turn as data.
    PromoteSideChatToMain {
        session_id: String,
        #[serde(default)]
        question_seq: Option<u64>,
    },
    /// Cancels an in-flight side chat question for `session_id`.
    CancelSideChat {
        session_id: String,
        #[serde(default)]
        question_seq: Option<u64>,
    },
    /// Lists MCP servers, plugins, and skills visible to `session_id`.
    ListExtensions {
        session_id: String,
    },
    /// Queries the scoped, redacted plugin and connection inventory without starting servers
    /// or probing secrets. Passing `session_id: None` returns global sources only.
    GetConnections {
        request_id: u64,
        #[serde(default)]
        session_id: Option<String>,
    },
    /// Checks declared setup prerequisites for one validated global connection
    /// without starting servers or sending credentials over the network.
    CheckConnectionSetup {
        request_id: u64,
        key: ConnectionKey,
        expected_revision: String,
    },
    /// Applies a single revision-checked global plugin or standalone MCP mutation.
    UpdateConnection {
        request_id: u64,
        action: ConnectionMutation,
        expected_revision: String,
    },
    /// Restarts a configured MCP server for `session_id`'s workspace.
    RestartMcpServer {
        session_id: String,
        server: String,
    },
    /// Spawns a delegated child subagent under the caller's session.
    SpawnAgent {
        session_id: String,
        prompt: String,
        backend: BackendKind,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        acp_agent: Option<String>,
        #[serde(default)]
        read_only: bool,
    },
    /// Lists persisted delegated subagents (all recent when `session_id` is `None`).
    ListSubagents {
        #[serde(default)]
        session_id: Option<String>,
    },
    /// Cancels a specific running delegated subagent (and its nested descendants).
    CancelAgent {
        session_id: String,
        agent_id: String,
    },
    /// Enqueues an unattended background task in the persistent task queue.
    EnqueueTask {
        workspace_root: String,
        prompt: String,
        #[serde(default)]
        backend: Option<BackendKind>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        acp_agent: Option<String>,
        #[serde(default)]
        isolation: TaskIsolation,
        autonomy_mode: AutonomyMode,
        #[serde(default)]
        verification_gate: Option<String>,
    },
    /// Lists all tasks in the persistent background task queue.
    ListTasks,
    /// Cancels a queued, running, or parked background task.
    CancelTask {
        task_id: String,
    },
    /// Requests a read-only cross-agent diff review of a worktree.
    RequestCrossReview {
        session_id: String,
        worktree_id: String,
        #[serde(default)]
        reviewer_backend: Option<BackendKind>,
        #[serde(default)]
        reviewer_model: Option<String>,
    },
    /// Dispatches findings from a cross-agent review back to the author session.
    AddressReviewFindings {
        session_id: String,
        review_id: String,
    },
    /// Searches persisted sessions by title and secret-redacted message text via FTS5.
    SearchSessions {
        query: String,
        #[serde(default)]
        limit: u32,
    },
    /// Resolves fuzzy `@` mention suggestions for `session_id`'s workspace.
    ResolveMentionQuery {
        session_id: String,
        query: String,
        #[serde(default)]
        limit: u32,
    },
    /// Queries hostname and Git branch metadata for a workspace directory.
    GetWorkspaceInfo {
        workspace_root: String,
    },
    /// Lists non-excluded files and directories under `session_id`'s workspace.
    ListWorkspaceFiles {
        session_id: String,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        request_id: Option<u64>,
    },
    /// Reads a line range from a workspace file, enforcing protected-path checks.
    ReadWorkspaceFile {
        session_id: String,
        path: String,
        #[serde(default)]
        start_line: Option<usize>,
        #[serde(default)]
        end_line: Option<usize>,
        #[serde(default)]
        request_id: Option<u64>,
    },
    /// Starts an interactive daemon-managed PTY terminal for `session_id`.
    StartTerminal {
        session_id: String,
        cols: u16,
        rows: u16,
    },
    /// Writes interactive user keystrokes to `session_id`'s PTY terminal.
    RunTerminalInput {
        session_id: String,
        data: SecretText,
    },
    /// Resizes `session_id`'s interactive PTY terminal.
    ResizeTerminal {
        session_id: String,
        cols: u16,
        rows: u16,
    },
    /// Closes `session_id`'s interactive PTY terminal and cleans up its process tree.
    CloseTerminal {
        session_id: String,
    },
    /// Reads the current global settings TOML, hash, API key sources, and restart-required keys.
    GetSettings,
    /// Computes local developer activity heatmap and usage breakdown (`days == 0` means all time).
    GetProfileStats {
        days: u32,
    },
    /// Enables or disables a discovered skill (global, plugin, or trusted project per workspace).
    ToggleSkill {
        skill_id: String,
        enabled: bool,
        #[serde(default)]
        workspace_root: Option<String>,
    },
    /// Validates and saves a global `SKILL.md`. A new one goes to
    /// `<config_dir>/skills/<name>/SKILL.md`.
    SaveSkill {
        name: String,
        content: SecretText,
        /// Hash of the text that `content` replaces. Without it the skill must be a new one.
        #[serde(default)]
        expected_sha256: Option<String>,
    },
    /// Reads the raw `SKILL.md` content for a skill visible to `workspace_root` (respecting trust).
    GetSkillContent {
        name: String,
        #[serde(default)]
        workspace_root: Option<String>,
    },
    /// Stores an LLM provider API key in the OS Keychain (never in `config.toml` or SQLite).
    SetProviderApiKey {
        provider: LlmProviderKind,
        api_key: SecretText,
    },
    /// Removes an LLM provider API key from the OS Keychain.
    DeleteProviderApiKey {
        provider: LlmProviderKind,
    },
    /// Queries recent permission audit log rows (privileged; never exposed to agent children).
    GetAuditLog {
        #[serde(default)]
        session_id: Option<String>,
        #[serde(default)]
        limit: u32,
    },
    /// Measures local SQLite, shadow Git, and worktree storage usage without following symlinks.
    GetDiskUsage {
        workspace_root: String,
    },
    /// Safely removes unused, clean, merged Zeal-managed worktrees under `.zeal/worktrees`.
    CleanupOrphanWorktrees {
        workspace_root: String,
    },
    /// Navigates `session_id`'s managed browser page to `url` on behalf of the user.
    BrowserNavigate {
        session_id: String,
        url: SecretText,
    },
    /// Opens the start page in `session_id`'s browser, if that session has no page yet.
    OpenBrowserTab {
        session_id: String,
    },
    /// Searches the web for `query` with the provider from the settings, on behalf of the user.
    SearchBrowser {
        session_id: String,
        query: SecretText,
    },
    /// Sends interactive pointer, wheel, text, or key input to `session_id`'s browser page.
    /// Deliberate input (everything except hover, button release, and `Reload`) claims control
    /// automatically before dispatching; `Reload` needs no takeover.
    BrowserUserInput {
        session_id: String,
        input: BrowserInput,
    },
    /// Grants (`take: true`) or releases (`take: false`) interactive user control of the browser.
    BrowserTakeover {
        session_id: String,
        take: bool,
    },
    /// Starts or stops live screencast frame delivery for `session_id`'s browser page.
    WatchBrowser {
        session_id: String,
        watch: bool,
    },
    /// Fits `session_id`'s browser page to the pane that shows it. The size is in logical
    /// pixels, and `scale_percent` is the display scale.
    ResizeBrowser {
        session_id: String,
        width: u32,
        height: u32,
        scale_percent: u16,
    },
    /// Closes `session_id`'s managed browser page (and browser process if it was the last page).
    CloseBrowser {
        session_id: String,
    },
    /// Deletes the persisted isolated browser profile directory for `workspace_root`.
    ClearBrowserProfile {
        workspace_root: String,
    },
    /// Queries detected browsers and optional profile size for `workspace_root`.
    GetBrowserInfo {
        #[serde(default)]
        workspace_root: Option<String>,
    },
    /// Queries trusted interactive shells detected on this machine without launching them.
    GetTerminalInfo,
    /// Reports whether this authenticated UI client currently has window focus
    /// (used for background-only desktop notifications).
    SetWindowFocus {
        focused: bool,
    },
    /// Lists the browsing history of `workspace_root` whose title or host contains `query`.
    GetBrowserHistory {
        workspace_root: String,
        query: SecretText,
    },
    /// Deletes one history entry of `workspace_root`. Cookies and sign-ins stay.
    DeleteBrowserHistoryEntry {
        workspace_root: String,
        entry_id: i64,
    },
    /// Deletes the whole browsing history of `workspace_root`. Cookies and sign-ins stay.
    ClearBrowserHistory {
        workspace_root: String,
    },
    /// Triggers an on-demand signed release check.
    CheckForUpdate,
    /// Asks the npm registry for the newest CLI versions. Nothing else contacts it.
    CheckCliUpdates,
    /// Installs or updates a provider CLI, only if `command` still matches the
    /// action core proposes. The text is compared, never executed.
    StartProviderSetup {
        backend: BackendKind,
        command: String,
    },
    /// Starts an interactive sign-in flow for an external CLI provider (`claude` or `codex`).
    StartProviderLogin {
        backend: BackendKind,
        method: ProviderLoginMethod,
        #[serde(default)]
        session_id: Option<String>,
        #[serde(default)]
        account: Option<String>,
    },
    /// Fetches the private sign-in URL and optional device code for a login started by this client.
    GetProviderLoginPrompt {
        login_id: String,
    },
    /// Cancels an active provider sign-in flow.
    CancelProviderLogin {
        login_id: String,
    },
    /// Signs out of an external CLI provider (`claude` or `codex`).
    SignOutProvider {
        backend: BackendKind,
        #[serde(default)]
        session_id: Option<String>,
        #[serde(default)]
        account: Option<String>,
    },
    /// Requests a graceful daemon shutdown (`force: true` interrupts running turns/tasks/terminals).
    ShutdownDaemon {
        #[serde(default)]
        force: bool,
    },
}

impl ClientCommand {
    /// Returns `true` if this command requires a verified human-initiated UI client
    /// (must be rejected if sent from a descendant of a daemon-spawned child process).
    #[must_use]
    pub fn is_privileged(&self) -> bool {
        matches!(
            self,
            Self::ApprovePermission { .. }
                | Self::DenyPermission { .. }
                | Self::SetAutonomyMode { .. }
                | Self::SetSessionBackend { .. }
                | Self::SwitchBackend { .. }
                | Self::TrustWorkspace { .. }
                | Self::RevokeWorkspaceTrust { .. }
                | Self::RestoreCheckpoint { .. }
                | Self::ApplyWorktreeHunks { .. }
                | Self::RemoveWorktree { .. }
                | Self::GetSessionChanges { .. }
                | Self::GetBranchChanges { .. }
                | Self::ListCheckoutBranches { .. }
                | Self::SwitchCheckoutBranch { .. }
                | Self::CreateWorktree { base: Some(_), .. }
                | Self::CreateSession {
                    account: Some(_),
                    ..
                }
                | Self::SetSessionPull { .. }
                | Self::GetSessionPulls { .. }
                | Self::SetPullDiscovery { .. }
                | Self::GetGitHubAccounts
                | Self::GetGitPreferences { .. }
                | Self::SetRepoPullDiscovery { .. }
                | Self::ConfigureGitHubAccount { .. }
                | Self::SetGitHubWriteRepos { .. }
                | Self::ForgetGitHubAccount { .. }
                | Self::GetPullTab { .. }
                | Self::GetPullReviewDetails { .. }
                | Self::GetPullJobLogExcerpt { .. }
                | Self::PreviewReviewFeedback { .. }
                | Self::SendReviewFeedback { .. }
                | Self::BuildPullDraft { .. }
                | Self::PreparePullMutation { .. }
                | Self::CancelPullMutation { .. }
                | Self::ConfirmPullMutation { .. }
                | Self::ReconcilePullMutation { .. }
                | Self::GetToolCallOutput { .. }
                | Self::GetSettings
                | Self::UpdateSettings { .. }
                | Self::ToggleSkill { .. }
                | Self::SaveSkill { .. }
                | Self::SetProviderApiKey { .. }
                | Self::DeleteProviderApiKey { .. }
                | Self::GetAuditLog { .. }
                | Self::CleanupOrphanWorktrees { .. }
                | Self::CompactSession { .. }
                | Self::PinContext { .. }
                | Self::UnpinContext { .. }
                | Self::SaveMemory { .. }
                | Self::ApproveMemory { .. }
                | Self::DeleteMemory { .. }
                | Self::SendPrompt { .. }
                | Self::RetryTurn { .. }
                | Self::SendSideChatMessage { .. }
                | Self::PromoteSideChatToMain { .. }
                | Self::GetConnections { .. }
                | Self::CheckConnectionSetup { .. }
                | Self::UpdateConnection { .. }
                | Self::RestartMcpServer { .. }
                | Self::SpawnAgent { .. }
                | Self::ListSubagents { .. }
                | Self::CancelAgent { .. }
                | Self::EnqueueTask { .. }
                | Self::CancelTask { .. }
                | Self::RequestCrossReview { .. }
                | Self::AddressReviewFindings { .. }
                | Self::RenameSession { .. }
                | Self::PinSession { .. }
                | Self::ArchiveSession { .. }
                | Self::MoveSessionWorkspace { .. }
                | Self::DeleteSession { .. }
                | Self::StartTerminal { .. }
                | Self::RunTerminalInput { .. }
                | Self::ResizeTerminal { .. }
                | Self::CloseTerminal { .. }
                | Self::GetTerminalInfo
                | Self::SetWindowFocus { .. }
                | Self::BrowserNavigate { .. }
                | Self::OpenBrowserTab { .. }
                | Self::SearchBrowser { .. }
                | Self::BrowserUserInput { .. }
                | Self::BrowserTakeover { .. }
                | Self::WatchBrowser { .. }
                | Self::ResizeBrowser { .. }
                | Self::CloseBrowser { .. }
                | Self::ClearBrowserProfile { .. }
                | Self::GetBrowserInfo { .. }
                | Self::GetBrowserHistory { .. }
                | Self::DeleteBrowserHistoryEntry { .. }
                | Self::ClearBrowserHistory { .. }
                | Self::CheckForUpdate
                | Self::StartProviderLogin { .. }
                | Self::GetProviderLoginPrompt { .. }
                | Self::CancelProviderLogin { .. }
                | Self::SignOutProvider { .. }
                | Self::CheckCliUpdates
                | Self::StartProviderSetup { .. }
                | Self::ShutdownDaemon { .. }
        )
    }
}

/// Sequenced event envelope emitted by `zeal-daemon` for a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub session_id: String,
    pub seq: u64,
    pub event: ServerEvent,
}

/// What a signed update check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateState {
    /// No newer signed stable release.
    Current,
    Available,
    /// The release server answered that nothing is published.
    NoRelease,
    /// The release server could not be reached, or answered with an error status.
    Offline,
    /// This build or platform cannot use signed updates.
    Unsupported,
    /// The check ran and could not be trusted or finished.
    Failed,
}

/// Domain events broadcast from `zeal-daemon` to subscribed clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    SessionCreated {
        session_id: String,
        title: String,
    },
    SessionUpdated {
        session_id: String,
        autonomy_mode: AutonomyMode,
        active_backend: BackendKind,
        model: Option<String>,
        #[serde(default)]
        acp_agent: Option<String>,
        #[serde(default)]
        reasoning_effort: Option<String>,
        #[serde(default)]
        account: Option<String>,
    },
    SessionList {
        sessions: Vec<SessionSummary>,
    },
    /// Authoritative sidebar activity change for any session (global, not stored).
    SessionActivityChanged {
        session_id: String,
        activity: SessionActivity,
    },
    ReplayComplete {
        session_id: String,
        last_seq: u64,
    },
    UserMessage {
        content: String,
    },
    AgentStateChanged {
        state: String,
    },
    ThinkingDelta {
        text: String,
    },
    TokenDelta {
        text: String,
    },
    ToolCallStarted {
        call_id: String,
        tool_name: String,
        input_summary: String,
        #[serde(default)]
        target: Option<String>,
        #[serde(default)]
        detail: Option<String>,
    },
    ToolCallOutput {
        call_id: String,
        chunk: String,
        is_error: bool,
    },
    ToolCallCompleted {
        call_id: String,
        is_error: bool,
        summary: String,
        #[serde(default)]
        status: Option<ToolCallStatus>,
        #[serde(default)]
        duration_ms: Option<u64>,
        #[serde(default)]
        output_preview: Option<String>,
        #[serde(default)]
        total_output_bytes: Option<u64>,
        #[serde(default)]
        truncated: bool,
        #[serde(default)]
        has_more_output: bool,
    },
    /// Direct reply to [`ClientCommand::GetToolCallOutput`] (never persisted).
    ToolCallOutputPage {
        session_id: String,
        call_id: String,
        content: String,
        offset_bytes: u64,
        next_offset_bytes: u64,
        retained_bytes: u64,
        total_bytes: u64,
        truncated_at_capture: bool,
        has_more: bool,
    },
    PermissionRequested {
        request_id: String,
        session_id: String,
        tool_name: String,
        summary: String,
        detail: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        details: Option<PermissionRequestDetails>,
    },
    PermissionResolved {
        request_id: String,
        decision: PermissionDecision,
        decided_by: String,
    },
    UsageUpdated {
        input_tokens: Option<u64>,
        cached_tokens: Option<u64>,
        output_tokens: Option<u64>,
        cost_micros: Option<u64>,
        /// The model's context limit, when the provider reports one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_window_tokens: Option<u64>,
    },
    /// Model ID reported by the executing provider for a turn.
    ModelReported {
        report: ModelReport,
    },
    RateLimitHit {
        backend: BackendKind,
        reset_at_unix: Option<i64>,
        message: String,
    },
    TurnCompleted,
    TurnCancelled,
    /// A turn ended without completing. Follows its `TurnSummary`, or stands alone for a
    /// prompt that never ran.
    TurnInterrupted {
        /// Sequence number of the user message that started the turn.
        #[serde(default)]
        turn_seq: u64,
        kind: TurnFailureKind,
        reason: String,
        #[serde(default)]
        hint: Option<String>,
        #[serde(default)]
        reset_at_unix: Option<i64>,
        #[serde(default)]
        has_partial_output: bool,
        /// A tool that can change something ran, or may have run.
        #[serde(default)]
        had_side_effects: bool,
        /// Such a tool was still running, so its result is unknown.
        #[serde(default)]
        ambiguous_tools: bool,
        #[serde(default)]
        affected_tools: Vec<String>,
    },
    /// The prompt at `user_seq` waits for `position` earlier pieces of work.
    TurnQueued {
        user_seq: u64,
        position: u32,
    },
    PlanUpdated {
        #[serde(default)]
        explanation: Option<String>,
        entries: Vec<PlanEntry>,
    },
    /// Structured end-of-turn summary emitted once per finished, failed, cancelled,
    /// or interrupted turn.
    TurnSummary {
        summary: Box<TurnSummary>,
    },
    Error {
        message: String,
    },
    CommandRejected {
        reason: String,
    },
    /// Trust state of a workspace. `files` is filled only in direct replies to
    /// trust commands and is empty in persisted session events.
    WorkspaceTrustStatus {
        workspace_root: String,
        state: WorkspaceTrustState,
        bundle_sha256: Option<String>,
        files: Vec<ProjectConfigFile>,
        notices: Vec<String>,
    },
    CheckpointCreated {
        checkpoint: CheckpointSummary,
    },
    CheckpointFailed {
        kind: CheckpointKind,
        reason: String,
    },
    CheckpointList {
        session_id: String,
        checkpoints: Vec<CheckpointSummary>,
    },
    CheckpointRestored {
        checkpoint_id: String,
        safety_checkpoint_id: String,
        restored_files: u32,
        deleted_files: u32,
        /// Paths left untouched because the safety checkpoint does not cover them.
        skipped: Vec<String>,
    },
    HookCompleted {
        stage: HookStage,
        hook: String,
        ok: bool,
        detail: String,
    },
    /// An `on_stop` gate failed. `feedback` is the exact prompt sent back to the agent.
    VerificationFailed {
        hook: String,
        attempt: u32,
        max_attempts: u32,
        feedback: String,
    },
    WorktreeStatusChanged {
        worktree: WorktreeSummary,
    },
    WorktreeList {
        worktrees: Vec<WorktreeSummary>,
    },
    DiffUpdated {
        worktree_id: String,
        files: Vec<FileDiff>,
    },
    /// Direct reply to [`ClientCommand::GetSessionChanges`] (never persisted).
    SessionChanges {
        session_id: String,
        generation: u64,
        checkout: SessionCheckoutIdentity,
        status: SessionChangesStatus,
    },
    /// Direct reply to [`ClientCommand::GetBranchChanges`] (never persisted).
    BranchChanges {
        session_id: String,
        generation: u64,
        comparison: BranchComparison,
        status: SessionChangesStatus,
    },
    /// Direct reply to [`ClientCommand::ListCheckoutBranches`] (never persisted).
    CheckoutBranches {
        session_id: String,
        list: CheckoutBranchList,
    },
    /// Direct reply to [`ClientCommand::SwitchCheckoutBranch`] (never persisted).
    CheckoutSwitched {
        session_id: String,
        branch: String,
    },
    /// Direct reply to [`ClientCommand::GetSessionPulls`] (never persisted).
    SessionPulls {
        session_id: String,
        generation: u64,
        discovery_enabled: bool,
        #[serde(default)]
        origin: Option<(String, String)>,
        #[serde(default)]
        branch: Option<String>,
        pulls: Vec<PullRecord>,
        #[serde(default)]
        suggestions: Vec<PullSuggestion>,
        #[serde(default)]
        discovery_outcome: Option<PullLookupOutcome>,
    },
    /// Non-persisted broadcast emitted when durable PR links or discovery consent change.
    SessionPullsUpdated {
        session_id: String,
        links: Vec<PullLink>,
        discovery_enabled: bool,
    },
    /// Requester-only answer to [`ClientCommand::GetGitPreferences`] (never persisted).
    GitPreferences {
        workspace_root: String,
        worktrees: WorktreeLocation,
        /// GitHub repository of the workspace.
        #[serde(default)]
        origin: Option<(String, String)>,
        repos: Vec<RepoPullDiscovery>,
    },
    /// Non-persisted broadcast of all stored discovery choices.
    RepoPullDiscoveryUpdated {
        repos: Vec<RepoPullDiscovery>,
    },
    /// Requester-only non-secret summary of configured GitHub accounts (never persisted).
    GitHubAccounts {
        accounts: Vec<GitHubAccountSummary>,
        #[serde(default)]
        error: Option<String>,
    },
    PullTab {
        request_id: u64,
        page: Result<PullTabPage, String>,
    },
    /// Requester-only PR review checks or discussion page (never persisted).
    PullReviewDetails {
        request_id: u64,
        generation: u64,
        target: ReviewTarget,
        #[serde(default)]
        resolved_head_sha: Option<String>,
        section: ReviewSection,
        #[serde(default)]
        checks: Option<Box<ChecksPage>>,
        #[serde(default)]
        discussion: Option<Box<DiscussionPage>>,
        #[serde(default)]
        failure: Option<ReviewFailureKind>,
        #[serde(default)]
        message: Option<String>,
        #[serde(default)]
        safe_url: Option<String>,
        fetched_at_unix: i64,
    },
    /// Requester-only bounded Actions job log excerpt (never persisted).
    PullJobLogExcerpt {
        request_id: u64,
        generation: u64,
        target: ReviewTarget,
        head_sha: String,
        job_id: u64,
        #[serde(default)]
        excerpt: Option<Box<JobLogExcerpt>>,
        #[serde(default)]
        failure: Option<ReviewFailureKind>,
        #[serde(default)]
        message: Option<String>,
        #[serde(default)]
        safe_url: Option<String>,
    },
    /// Requester-only preview of explicitly selected review feedback (never persisted).
    ReviewFeedbackPreview {
        request_id: u64,
        #[serde(default)]
        preview: Option<Box<FeedbackPreview>>,
        #[serde(default)]
        error: Option<String>,
    },
    /// Requester-only outcome of submitting a feedback preview (never persisted).
    ReviewFeedbackSent {
        preview_id: String,
        sent: bool,
        #[serde(default)]
        error: Option<String>,
    },
    /// Requester-only local PR draft built from session evidence (never persisted).
    PullDraftBuilt {
        request_id: u64,
        session_id: String,
        #[serde(default)]
        draft: Option<Box<PullDraftEvidence>>,
        #[serde(default)]
        error: Option<String>,
    },
    /// Requester-only single-use PR mutation preview (never persisted).
    PullMutationPrepared {
        request_id: u64,
        #[serde(default)]
        preview: Option<Box<PendingPullPreview>>,
        #[serde(default)]
        error: Option<String>,
    },
    /// Requester-only confirmation of PR mutation preview cancellation (never persisted).
    PullMutationCancelled {
        preview_id: String,
        cancelled: bool,
    },
    /// Requester-only outcome of a PR mutation or reconciliation (never persisted).
    PullMutationResult {
        #[serde(default)]
        preview_id: Option<String>,
        #[serde(default)]
        request_id: Option<u64>,
        outcome: PullMutationOutcome,
    },
    WorktreeMerged {
        worktree_id: String,
        applied_files: Vec<String>,
        applied_hunks: usize,
        applied_hunk_ids: Vec<String>,
    },
    HandoffCreated {
        handoff_id: String,
        session_id: String,
        from_backend: BackendKind,
        to_backend: BackendKind,
        reason: String,
        summary_md: String,
    },
    ProviderHealthUpdated {
        providers: Vec<ProviderHealthEntry>,
    },
    ContextCompacted {
        summary: String,
        through_seq: u64,
        tokens_before: u64,
        tokens_after: u64,
        automatic: bool,
    },
    ContextCompactionFailed {
        reason: String,
    },
    ContextTainted {
        source: String,
    },
    PinnedContext {
        session_id: String,
        pins: Vec<PinnedItem>,
    },
    MemoryList {
        memories: Vec<MemoryEntry>,
    },
    MemoryChanged {
        change: MemoryChange,
        memory: MemoryEntry,
    },
    UsageReport {
        days: u32,
        rows: Vec<UsageRow>,
    },
    ContextAttached {
        items: Vec<AttachedItem>,
    },
    ExtensionNotice {
        source: String,
        message: String,
    },
    SideChatQuestion {
        content: String,
        fresh: bool,
        #[serde(default)]
        thread_id: Option<String>,
        #[serde(default)]
        quote: Option<String>,
        #[serde(default)]
        target: Option<SideChatTarget>,
    },
    SideChatAnswer {
        question_seq: u64,
        content: String,
        error: Option<String>,
    },
    SideChatPromoted {
        question_seq: u64,
    },
    ExtensionList {
        servers: Vec<McpServerInfo>,
        plugins: Vec<PluginInfo>,
        skills: Vec<SkillInfo>,
    },
    /// Direct reply to [`ClientCommand::GetConnections`] (never persisted or broadcast).
    ConnectionsSnapshot {
        request_id: u64,
        #[serde(default)]
        session_id: Option<String>,
        revision: String,
        #[serde(default)]
        workspace_trusted: Option<bool>,
        plugins_dir_hint: String,
        entries: Vec<ConnectionEntry>,
    },
    /// Direct reply to [`ClientCommand::CheckConnectionSetup`] (never persisted or broadcast).
    ConnectionSetupChecked {
        request_id: u64,
        key: ConnectionKey,
        revision: String,
        prerequisites: Vec<ConnectionPrerequisiteCheck>,
        ready_to_connect: bool,
        #[serde(default)]
        detail: Option<String>,
    },
    /// Direct reply to [`ClientCommand::UpdateConnection`] on success (never persisted or broadcast).
    ConnectionUpdated {
        request_id: u64,
        action: ConnectionMutation,
        revision: String,
        #[serde(default)]
        note: Option<String>,
    },
    /// Direct reply when a connection setup check or mutation fails (never persisted or broadcast).
    ConnectionActionFailed {
        request_id: u64,
        reason: String,
    },
    SubagentUpdated {
        agent: SubagentSummary,
    },
    /// Direct reply to [`ClientCommand::ListSubagents`] (never persisted).
    SubagentList {
        #[serde(default)]
        session_id: Option<String>,
        agents: Vec<SubagentSummary>,
    },
    TaskQueueUpdated {
        tasks: Vec<TaskSummary>,
    },
    CrossReviewCompleted {
        review: CrossReviewSummary,
    },
    SessionSearchResults {
        query: String,
        matches: Vec<SessionSearchMatch>,
    },
    MentionSuggestions {
        query: String,
        items: Vec<MentionSuggestion>,
    },
    WorkspaceInfo {
        workspace_root: String,
        hostname: String,
        git_branch: Option<String>,
        is_git_repo: bool,
    },
    WorkspaceFileList {
        session_id: String,
        path: Option<String>,
        entries: Vec<WorkspaceFileEntry>,
        #[serde(default)]
        request_id: Option<u64>,
    },
    WorkspaceFileContent {
        session_id: String,
        path: String,
        start_line: usize,
        total_lines: usize,
        truncated: bool,
        content: String,
        #[serde(default)]
        request_id: Option<u64>,
    },
    /// Answers `StartTerminal`, for a new terminal and for one that was already running.
    /// Also sent again when a client missed output.
    TerminalStarted {
        session_id: String,
        /// Tells this terminal from earlier ones of the same session, which have lower ids.
        terminal_id: u64,
        /// Number of the last output that `tail` includes.
        output_seq: u64,
        /// Recent output, which replaces everything the client shows.
        tail: String,
    },
    TerminalOutput {
        session_id: String,
        terminal_id: u64,
        /// Counts up by one with every output of this terminal.
        output_seq: u64,
        data: String,
    },
    TerminalExited {
        session_id: String,
        terminal_id: u64,
        exit_code: Option<i32>,
    },
    SettingsSnapshot {
        raw_toml: SecretText,
        sha256: String,
        #[serde(default)]
        provider_keys: Vec<ProviderKeyStatus>,
        #[serde(default)]
        available_backends: Vec<BackendAvailability>,
        #[serde(default)]
        restart_required: Vec<String>,
        /// Why the text is not in effect, if it is not: the last valid settings still are.
        #[serde(default)]
        problem: Option<String>,
        #[serde(default)]
        sandbox_support: Option<SandboxSupport>,
        #[serde(default)]
        setup_status: Option<SetupStatus>,
        #[serde(default)]
        has_prior_sessions: bool,
        #[serde(default)]
        provider_health: Vec<ProviderHealthEntry>,
    },
    SettingsReloaded {
        raw_toml: SecretText,
        sha256: String,
        #[serde(default)]
        provider_keys: Vec<ProviderKeyStatus>,
        #[serde(default)]
        available_backends: Vec<BackendAvailability>,
        #[serde(default)]
        restart_required: Vec<String>,
        /// Why the text is not in effect, if it is not: the last valid settings still are.
        #[serde(default)]
        problem: Option<String>,
        #[serde(default)]
        sandbox_support: Option<SandboxSupport>,
        #[serde(default)]
        setup_status: Option<SetupStatus>,
        #[serde(default)]
        has_prior_sessions: bool,
        #[serde(default)]
        provider_health: Vec<ProviderHealthEntry>,
    },
    ProfileStatsReport {
        stats: ProfileStats,
    },
    SkillSaved {
        name: String,
        path: String,
        sha256: String,
    },
    SkillContent {
        name: String,
        scope: ExtensionScope,
        path: String,
        content: SecretText,
        sha256: String,
    },
    AuditLogReport {
        entries: Vec<AuditLogEntry>,
    },
    DiskUsageReportEvent {
        report: DiskUsageReport,
    },
    OrphanWorktreesCleaned {
        removed: u32,
        #[serde(default)]
        kept: Vec<KeptWorktree>,
    },
    /// Current lifecycle, location, and takeover state of a session's managed browser page.
    BrowserStatus {
        session_id: String,
        phase: BrowserPhase,
        url: SecretText,
        title: SecretText,
        taken_over: bool,
        #[serde(default)]
        message: Option<String>,
        /// Page point of the agent's last click, while the page still shows what it clicked.
        #[serde(default)]
        click: Option<(i32, i32)>,
    },
    /// One base64-encoded JPEG live-view frame from a watched browser page.
    BrowserFrame {
        session_id: String,
        frame_seq: u64,
        width: u32,
        height: u32,
        data: SecretText,
    },
    /// One console, exception, or failed network entry from a managed browser page.
    BrowserConsoleEvent {
        session_id: String,
        entry: BrowserLogEntry,
    },
    /// Detected browsers and optional profile storage size for Settings -> Browser.
    BrowserInfo {
        detected: Vec<DetectedBrowser>,
        #[serde(default)]
        profile_bytes: Option<u64>,
    },
    /// Trusted interactive shells detected on this machine for Settings -> Terminal.
    TerminalInfo {
        detected_shells: Vec<DetectedShell>,
        default_shell_label: String,
    },
    /// Browsing history of one workspace, newest first, for Settings -> History.
    BrowserHistory {
        workspace_root: String,
        entries: Vec<BrowserHistoryEntry>,
    },
    /// Result of a scheduled or on-demand signed update check.
    UpdateStatus {
        current_version: String,
        #[serde(default)]
        latest_version: Option<String>,
        message: String,
        state: UpdateState,
    },
    /// Status update for an external CLI provider sign-in or sign-out flow.
    ProviderLoginUpdated {
        status: ProviderLoginStatus,
    },
    /// Complete replacement. A provider that is missing has not been checked, or is signed out.
    /// Never stored.
    ProviderModelsUpdated {
        providers: Vec<ProviderModels>,
    },
    /// Private sign-in URL and optional device code delivered only to the initiating client.
    ProviderLoginPrompt {
        login_id: String,
        url: SecretText,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_code: Option<SecretText>,
    },
    /// Broadcast to every connected client just before `zeal-daemon` shuts down.
    DaemonStopping {
        reason: String,
    },
}

impl ServerEvent {
    /// Returns `true` if this event must only be delivered to clients allowed
    /// privileged commands (never to descendants of daemon-spawned child processes).
    #[must_use]
    pub fn is_privileged(&self) -> bool {
        match self {
            Self::SettingsSnapshot { .. }
            | Self::SettingsReloaded { .. }
            | Self::AuditLogReport { .. }
            | Self::TerminalStarted { .. }
            | Self::TerminalOutput { .. }
            | Self::TerminalExited { .. }
            | Self::TerminalInfo { .. }
            | Self::BrowserStatus { .. }
            | Self::BrowserFrame { .. }
            | Self::BrowserConsoleEvent { .. }
            | Self::BrowserInfo { .. }
            | Self::BrowserHistory { .. }
            | Self::UpdateStatus { .. }
            | Self::SessionChanges { .. }
            | Self::BranchChanges { .. }
            | Self::CheckoutBranches { .. }
            | Self::CheckoutSwitched { .. }
            | Self::SessionPulls { .. }
            | Self::SessionPullsUpdated { .. }
            | Self::GitHubAccounts { .. }
            | Self::GitPreferences { .. }
            | Self::RepoPullDiscoveryUpdated { .. }
            | Self::PullTab { .. }
            | Self::PullReviewDetails { .. }
            | Self::PullJobLogExcerpt { .. }
            | Self::ReviewFeedbackPreview { .. }
            | Self::ReviewFeedbackSent { .. }
            | Self::PullDraftBuilt { .. }
            | Self::PullMutationPrepared { .. }
            | Self::PullMutationCancelled { .. }
            | Self::PullMutationResult { .. }
            | Self::ToolCallOutputPage { .. }
            | Self::SubagentList { .. }
            | Self::ConnectionsSnapshot { .. }
            | Self::ConnectionSetupChecked { .. }
            | Self::ConnectionUpdated { .. }
            | Self::ConnectionActionFailed { .. }
            | Self::ProviderLoginUpdated { .. }
            | Self::ProviderLoginPrompt { .. }
            | Self::ProviderModelsUpdated { .. } => true,

            Self::SessionCreated { .. }
            | Self::SessionUpdated { .. }
            | Self::SessionList { .. }
            | Self::SessionActivityChanged { .. }
            | Self::ReplayComplete { .. }
            | Self::UserMessage { .. }
            | Self::AgentStateChanged { .. }
            | Self::ThinkingDelta { .. }
            | Self::TokenDelta { .. }
            | Self::ToolCallStarted { .. }
            | Self::ToolCallOutput { .. }
            | Self::ToolCallCompleted { .. }
            | Self::PermissionRequested { .. }
            | Self::PermissionResolved { .. }
            | Self::UsageUpdated { .. }
            | Self::ModelReported { .. }
            | Self::RateLimitHit { .. }
            | Self::TurnCompleted
            | Self::TurnCancelled
            | Self::TurnInterrupted { .. }
            | Self::TurnQueued { .. }
            | Self::PlanUpdated { .. }
            | Self::TurnSummary { .. }
            | Self::Error { .. }
            | Self::CommandRejected { .. }
            | Self::WorkspaceTrustStatus { .. }
            | Self::CheckpointCreated { .. }
            | Self::CheckpointFailed { .. }
            | Self::CheckpointList { .. }
            | Self::CheckpointRestored { .. }
            | Self::HookCompleted { .. }
            | Self::VerificationFailed { .. }
            | Self::WorktreeStatusChanged { .. }
            | Self::WorktreeList { .. }
            | Self::DiffUpdated { .. }
            | Self::WorktreeMerged { .. }
            | Self::HandoffCreated { .. }
            | Self::ProviderHealthUpdated { .. }
            | Self::ContextCompacted { .. }
            | Self::ContextCompactionFailed { .. }
            | Self::ContextTainted { .. }
            | Self::PinnedContext { .. }
            | Self::MemoryList { .. }
            | Self::MemoryChanged { .. }
            | Self::UsageReport { .. }
            | Self::ContextAttached { .. }
            | Self::ExtensionNotice { .. }
            | Self::SideChatQuestion { .. }
            | Self::SideChatAnswer { .. }
            | Self::SideChatPromoted { .. }
            | Self::ExtensionList { .. }
            | Self::SubagentUpdated { .. }
            | Self::TaskQueueUpdated { .. }
            | Self::CrossReviewCompleted { .. }
            | Self::SessionSearchResults { .. }
            | Self::MentionSuggestions { .. }
            | Self::WorkspaceInfo { .. }
            | Self::WorkspaceFileList { .. }
            | Self::WorkspaceFileContent { .. }
            | Self::ProfileStatsReport { .. }
            | Self::SkillSaved { .. }
            | Self::SkillContent { .. }
            | Self::DiskUsageReportEvent { .. }
            | Self::OrphanWorktreesCleaned { .. }
            | Self::DaemonStopping { .. } => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_debug_redacts_control_token() {
        let secret = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let hello = Hello {
            protocol_version: PROTOCOL_VERSION,
            client_kind: ClientKind::Tui,
            control_token: secret.to_string(),
        };
        let dbg = format!("{hello:?}");
        assert!(dbg.contains("<redacted>"));
        assert!(!dbg.contains(secret));
    }
}
