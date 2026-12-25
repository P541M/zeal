//! Shared IPC wire protocol types and framing for Zeal.

pub mod frame;
pub mod redact;

pub use frame::{MAX_FRAME_BYTES, ProtocolError, read_frame, write_frame};
pub use redact::{StreamRedactor, redact_secrets};

use serde::{Deserialize, Serialize};

/// Current Zeal daemon IPC protocol version.
pub const PROTOCOL_VERSION: u32 = 11;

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
    pub created_at: i64,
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

/// Wire summary for a delegated child subagent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentSummary {
    pub agent_id: String,
    #[serde(default)]
    pub parent_agent_id: Option<String>,
    pub session_id: String,
    pub backend: BackendKind,
    #[serde(default)]
    pub worktree_id: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    pub autonomy_mode: AutonomyMode,
    pub status: String,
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
    RateLimited { reset_at_unix: Option<i64> },
    Unavailable { reason: String },
}

/// Health snapshot for one agent backend (or ACP preset).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderHealthEntry {
    pub backend: BackendKind,
    #[serde(default)]
    pub acp_agent: Option<String>,
    pub status: ProviderHealthStatus,
    pub last_checked_at: i64,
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

/// Activation state of a discovered `SKILL.md` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillState {
    Active,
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

/// Commands sent from a client (TUI, GUI, CLI, or test harness) to `zeal-daemon`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    },
    ListSessions,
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
    },
    CreateWorktree {
        session_id: String,
        #[serde(default)]
        label: Option<String>,
    },
    ListWorktrees {
        session_id: String,
    },
    GetWorktreeDiff {
        worktree_id: String,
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
        raw_toml: String,
    },
    SwitchBackend {
        session_id: String,
        target_backend: BackendKind,
        #[serde(default)]
        target_model: Option<String>,
        #[serde(default)]
        target_acp_agent: Option<String>,
        #[serde(default)]
        reason: Option<String>,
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
    },
    /// Lists MCP servers, plugins, and skills visible to `session_id`.
    ListExtensions {
        session_id: String,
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
    },
    /// Reads a line range from a workspace file, enforcing protected-path checks.
    ReadWorkspaceFile {
        session_id: String,
        path: String,
        #[serde(default)]
        start_line: Option<usize>,
        #[serde(default)]
        end_line: Option<usize>,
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
        data: String,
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
}

impl std::fmt::Debug for ClientCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CreateSession {
                workspace_root,
                title,
                backend,
                model,
                autonomy_mode,
                acp_agent,
            } => f
                .debug_struct("CreateSession")
                .field("workspace_root", workspace_root)
                .field("title", title)
                .field("backend", backend)
                .field("model", model)
                .field("autonomy_mode", autonomy_mode)
                .field("acp_agent", acp_agent)
                .finish(),
            Self::ListSessions => f.write_str("ListSessions"),
            Self::SubscribeSession {
                session_id,
                last_seen_seq,
            } => f
                .debug_struct("SubscribeSession")
                .field("session_id", session_id)
                .field("last_seen_seq", last_seen_seq)
                .finish(),
            Self::SendMessage {
                session_id,
                content,
            } => f
                .debug_struct("SendMessage")
                .field("session_id", session_id)
                .field("content", content)
                .finish(),
            Self::CancelTurn { session_id } => f
                .debug_struct("CancelTurn")
                .field("session_id", session_id)
                .finish(),
            Self::ApprovePermission { request_id, scope } => f
                .debug_struct("ApprovePermission")
                .field("request_id", request_id)
                .field("scope", scope)
                .finish(),
            Self::DenyPermission { request_id, reason } => f
                .debug_struct("DenyPermission")
                .field("request_id", request_id)
                .field("reason", reason)
                .finish(),
            Self::SetAutonomyMode { session_id, mode } => f
                .debug_struct("SetAutonomyMode")
                .field("session_id", session_id)
                .field("mode", mode)
                .finish(),
            Self::SetSessionBackend {
                session_id,
                backend,
                model,
                acp_agent,
            } => f
                .debug_struct("SetSessionBackend")
                .field("session_id", session_id)
                .field("backend", backend)
                .field("model", model)
                .field("acp_agent", acp_agent)
                .finish(),
            Self::CreateWorktree { session_id, label } => f
                .debug_struct("CreateWorktree")
                .field("session_id", session_id)
                .field("label", label)
                .finish(),
            Self::ListWorktrees { session_id } => f
                .debug_struct("ListWorktrees")
                .field("session_id", session_id)
                .finish(),
            Self::GetWorktreeDiff { worktree_id } => f
                .debug_struct("GetWorktreeDiff")
                .field("worktree_id", worktree_id)
                .finish(),
            Self::ApplyWorktreeHunks {
                worktree_id,
                selected_hunk_ids,
            } => f
                .debug_struct("ApplyWorktreeHunks")
                .field("worktree_id", worktree_id)
                .field("selected_hunk_ids", selected_hunk_ids)
                .finish(),
            Self::RemoveWorktree { worktree_id, force } => f
                .debug_struct("RemoveWorktree")
                .field("worktree_id", worktree_id)
                .field("force", force)
                .finish(),
            Self::GetWorkspaceTrust { workspace } => f
                .debug_struct("GetWorkspaceTrust")
                .field("workspace", workspace)
                .finish(),
            Self::TrustWorkspace {
                workspace,
                bundle_sha256,
            } => f
                .debug_struct("TrustWorkspace")
                .field("workspace", workspace)
                .field("bundle_sha256", bundle_sha256)
                .finish(),
            Self::RevokeWorkspaceTrust { workspace } => f
                .debug_struct("RevokeWorkspaceTrust")
                .field("workspace", workspace)
                .finish(),
            Self::ResyncSession { session_id } => f
                .debug_struct("ResyncSession")
                .field("session_id", session_id)
                .finish(),
            Self::ListCheckpoints { session_id } => f
                .debug_struct("ListCheckpoints")
                .field("session_id", session_id)
                .finish(),
            Self::RestoreCheckpoint {
                session_id,
                checkpoint_id,
            } => f
                .debug_struct("RestoreCheckpoint")
                .field("session_id", session_id)
                .field("checkpoint_id", checkpoint_id)
                .finish(),
            Self::UpdateSettings { raw_toml } => f
                .debug_struct("UpdateSettings")
                .field("raw_toml", raw_toml)
                .finish(),
            Self::SwitchBackend {
                session_id,
                target_backend,
                target_model,
                target_acp_agent,
                reason,
            } => f
                .debug_struct("SwitchBackend")
                .field("session_id", session_id)
                .field("target_backend", target_backend)
                .field("target_model", target_model)
                .field("target_acp_agent", target_acp_agent)
                .field("reason", reason)
                .finish(),
            Self::CheckProviderHealth => f.write_str("CheckProviderHealth"),
            Self::CompactSession { session_id } => f
                .debug_struct("CompactSession")
                .field("session_id", session_id)
                .finish(),
            Self::PinContext { session_id, source } => f
                .debug_struct("PinContext")
                .field("session_id", session_id)
                .field("source", source)
                .finish(),
            Self::UnpinContext { session_id, pin_id } => f
                .debug_struct("UnpinContext")
                .field("session_id", session_id)
                .field("pin_id", pin_id)
                .finish(),
            Self::SaveMemory {
                session_id,
                scope,
                content,
            } => f
                .debug_struct("SaveMemory")
                .field("session_id", session_id)
                .field("scope", scope)
                .field("content", content)
                .finish(),
            Self::ApproveMemory {
                session_id,
                memory_id,
            } => f
                .debug_struct("ApproveMemory")
                .field("session_id", session_id)
                .field("memory_id", memory_id)
                .finish(),
            Self::DeleteMemory {
                session_id,
                memory_id,
            } => f
                .debug_struct("DeleteMemory")
                .field("session_id", session_id)
                .field("memory_id", memory_id)
                .finish(),
            Self::ListPins { session_id } => f
                .debug_struct("ListPins")
                .field("session_id", session_id)
                .finish(),
            Self::ListMemories { session_id, query } => f
                .debug_struct("ListMemories")
                .field("session_id", session_id)
                .field("query", query)
                .finish(),
            Self::GetUsage { session_id, days } => f
                .debug_struct("GetUsage")
                .field("session_id", session_id)
                .field("days", days)
                .finish(),
            Self::SendPrompt {
                session_id,
                content,
            } => f
                .debug_struct("SendPrompt")
                .field("session_id", session_id)
                .field("content", content)
                .finish(),
            Self::SendSideChatMessage {
                session_id,
                content,
                fresh,
            } => f
                .debug_struct("SendSideChatMessage")
                .field("session_id", session_id)
                .field("content", content)
                .field("fresh", fresh)
                .finish(),
            Self::PromoteSideChatToMain {
                session_id,
                question_seq,
            } => f
                .debug_struct("PromoteSideChatToMain")
                .field("session_id", session_id)
                .field("question_seq", question_seq)
                .finish(),
            Self::CancelSideChat { session_id } => f
                .debug_struct("CancelSideChat")
                .field("session_id", session_id)
                .finish(),
            Self::ListExtensions { session_id } => f
                .debug_struct("ListExtensions")
                .field("session_id", session_id)
                .finish(),
            Self::RestartMcpServer { session_id, server } => f
                .debug_struct("RestartMcpServer")
                .field("session_id", session_id)
                .field("server", server)
                .finish(),
            Self::SpawnAgent {
                session_id,
                prompt,
                backend,
                model,
                acp_agent,
                read_only,
            } => f
                .debug_struct("SpawnAgent")
                .field("session_id", session_id)
                .field("prompt", prompt)
                .field("backend", backend)
                .field("model", model)
                .field("acp_agent", acp_agent)
                .field("read_only", read_only)
                .finish(),
            Self::EnqueueTask {
                workspace_root,
                prompt,
                backend,
                model,
                acp_agent,
                isolation,
                autonomy_mode,
                verification_gate,
            } => f
                .debug_struct("EnqueueTask")
                .field("workspace_root", workspace_root)
                .field("prompt", prompt)
                .field("backend", backend)
                .field("model", model)
                .field("acp_agent", acp_agent)
                .field("isolation", isolation)
                .field("autonomy_mode", autonomy_mode)
                .field("verification_gate", verification_gate)
                .finish(),
            Self::ListTasks => f.write_str("ListTasks"),
            Self::CancelTask { task_id } => f
                .debug_struct("CancelTask")
                .field("task_id", task_id)
                .finish(),
            Self::RequestCrossReview {
                session_id,
                worktree_id,
                reviewer_backend,
                reviewer_model,
            } => f
                .debug_struct("RequestCrossReview")
                .field("session_id", session_id)
                .field("worktree_id", worktree_id)
                .field("reviewer_backend", reviewer_backend)
                .field("reviewer_model", reviewer_model)
                .finish(),
            Self::AddressReviewFindings {
                session_id,
                review_id,
            } => f
                .debug_struct("AddressReviewFindings")
                .field("session_id", session_id)
                .field("review_id", review_id)
                .finish(),
            Self::SearchSessions { query, limit } => f
                .debug_struct("SearchSessions")
                .field("query", query)
                .field("limit", limit)
                .finish(),
            Self::ResolveMentionQuery {
                session_id,
                query,
                limit,
            } => f
                .debug_struct("ResolveMentionQuery")
                .field("session_id", session_id)
                .field("query", query)
                .field("limit", limit)
                .finish(),
            Self::GetWorkspaceInfo { workspace_root } => f
                .debug_struct("GetWorkspaceInfo")
                .field("workspace_root", workspace_root)
                .finish(),
            Self::ListWorkspaceFiles { session_id, path } => f
                .debug_struct("ListWorkspaceFiles")
                .field("session_id", session_id)
                .field("path", path)
                .finish(),
            Self::ReadWorkspaceFile {
                session_id,
                path,
                start_line,
                end_line,
            } => f
                .debug_struct("ReadWorkspaceFile")
                .field("session_id", session_id)
                .field("path", path)
                .field("start_line", start_line)
                .field("end_line", end_line)
                .finish(),
            Self::StartTerminal {
                session_id,
                cols,
                rows,
            } => f
                .debug_struct("StartTerminal")
                .field("session_id", session_id)
                .field("cols", cols)
                .field("rows", rows)
                .finish(),
            Self::RunTerminalInput {
                session_id,
                data: _,
            } => f
                .debug_struct("RunTerminalInput")
                .field("session_id", session_id)
                .field("data", &"<redacted>")
                .finish(),
            Self::ResizeTerminal {
                session_id,
                cols,
                rows,
            } => f
                .debug_struct("ResizeTerminal")
                .field("session_id", session_id)
                .field("cols", cols)
                .field("rows", rows)
                .finish(),
            Self::CloseTerminal { session_id } => f
                .debug_struct("CloseTerminal")
                .field("session_id", session_id)
                .finish(),
        }
    }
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
                | Self::UpdateSettings { .. }
                | Self::CompactSession { .. }
                | Self::PinContext { .. }
                | Self::UnpinContext { .. }
                | Self::SaveMemory { .. }
                | Self::ApproveMemory { .. }
                | Self::DeleteMemory { .. }
                | Self::SendPrompt { .. }
                | Self::SendSideChatMessage { .. }
                | Self::PromoteSideChatToMain { .. }
                | Self::RestartMcpServer { .. }
                | Self::SpawnAgent { .. }
                | Self::EnqueueTask { .. }
                | Self::CancelTask { .. }
                | Self::RequestCrossReview { .. }
                | Self::AddressReviewFindings { .. }
                | Self::StartTerminal { .. }
                | Self::RunTerminalInput { .. }
                | Self::ResizeTerminal { .. }
                | Self::CloseTerminal { .. }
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
    },
    SessionList {
        sessions: Vec<SessionSummary>,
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
    },
    PermissionRequested {
        request_id: String,
        session_id: String,
        tool_name: String,
        summary: String,
        detail: String,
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
    },
    RateLimitHit {
        backend: BackendKind,
        reset_at_unix: Option<i64>,
        message: String,
    },
    TurnCompleted,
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
    WorktreeMerged {
        worktree_id: String,
        applied_files: Vec<String>,
        applied_hunks: usize,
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
    SubagentUpdated {
        agent: SubagentSummary,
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
    },
    WorkspaceFileContent {
        session_id: String,
        path: String,
        start_line: usize,
        total_lines: usize,
        truncated: bool,
        content: String,
    },
    TerminalOutput {
        session_id: String,
        data: String,
    },
    TerminalExited {
        session_id: String,
        exit_code: Option<i32>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_version_is_nonzero() {
        assert_eq!(PROTOCOL_VERSION, 11);
    }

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
