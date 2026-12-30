//! Workspace Trust: hash-pinned activation of repo-local configuration (D19).

use crate::CoreError;
use crate::config::{AcpAgentEntry, LspServerConfig, validate_lsp_server};
use crate::hooks::{HookSet, HookSource};
use crate::permissions::{PolicyOverlay, redact_secrets, strip_windows_verbatim_prefix};
use crate::store::EventStore;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use zeal_mcp::{McpServerConfig, Origin, ValueRef};
use zeal_protocol::{AutonomyMode, ProjectConfigFile, ServerEvent, WorkspaceTrustState};
use zeal_tools::sha256_hex;

/// Largest accepted project configuration file.
const MAX_FILE_BYTES: u64 = 256 * 1024;

/// Largest accepted combined size of all covered files in one bundle.
const MAX_TOTAL_BYTES: u64 = 4 * 1024 * 1024;

/// Maximum number of covered files in one bundle.
const MAX_FILES: usize = 256;

/// Maximum subdirectory depth when walking `.claude/commands`, `.claude/skills`, or `.codex/rules`.
const MAX_WALK_DEPTH: usize = 16;

/// Maximum total directory entries visited across the entire bundle walk.
const MAX_VISITED_ENTRIES: usize = 20_000;

/// Holds secrets: a change needs a new review, but the content is not shown.
const SECRET_AGENT_FILE: &str = ".gemini/.env";

/// Files that the ACP agents Antigravity, Gemini CLI, and OpenCode read from a
/// repository: they configure servers, hooks, and plugins, which run programs.
const ACP_AGENT_FILES: &[(&str, &[&str])] = &[
    (".agent", &["hooks.json", "mcp_config.json"]),
    (".agents", &["hooks.json", "mcp_config.json"]),
    (".gemini", &["settings.json", ".env"]),
    (
        ".opencode",
        &["opencode.json", "opencode.jsonc", "package.json"],
    ),
];

/// Directories of these agents and which of their files are covered. OpenCode accepts
/// the singular and the plural form, and Antigravity still reads the older `.agent`.
const ACP_AGENT_DIRS: &[(&str, FileMatch, &[&str])] = &[
    (".agent", FileMatch::Any, &["plugins"]),
    (".agent", FileMatch::MarkdownExt, &["rules", "workflows"]),
    (".agent", FileMatch::SkillMd, &["skills"]),
    (".agents", FileMatch::Any, &["plugins"]),
    (".agents", FileMatch::MarkdownExt, &["rules", "workflows"]),
    (".agents", FileMatch::SkillMd, &["skills"]),
    (
        ".gemini",
        FileMatch::Any,
        &["agents", "commands", "extensions", "hooks", "policies"],
    ),
    (".gemini", FileMatch::SkillMd, &["skills"]),
    (
        ".opencode",
        FileMatch::Any,
        &[
            "agent", "agents", "command", "commands", "mode", "modes", "plugin", "plugins", "tool",
            "tools",
        ],
    ),
    (".opencode", FileMatch::SkillMd, &["skill", "skills"]),
];

/// Files that agents look for in the workspace and in every directory above it.
///
/// `bunfig.toml` can name scripts that the runtime of OpenCode loads when it starts.
pub(crate) const FILES_IN_ALL_PARENTS: &[&str] = &[
    ".mcp.json",
    "opencode.json",
    "opencode.jsonc",
    "bunfig.toml",
];

/// Prefix of the bundle hash input, so the format can change without collisions.
const BUNDLE_DOMAIN: &str = "zeal-trust-v4";

/// Language server settings a trusted project's `.zeal/config.toml` may contribute.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectLsp {
    pub enabled: Option<bool>,
    pub run_project_code: Option<bool>,
    pub servers: BTreeMap<String, LspServerConfig>,
}

/// MCP server settings a trusted project's `.zeal/config.toml` may contribute.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectMcp {
    pub servers: BTreeMap<String, McpServerConfig>,
    pub disabled: Vec<String>,
}

/// Configuration a trusted repository contributes to a turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectPolicy {
    pub overlay: PolicyOverlay,
    pub hooks: HookSet,
    pub lsp: ProjectLsp,
    pub mcp: ProjectMcp,
    /// Custom ACP binaries declared in `.zeal/config.toml` (only populated when trusted).
    pub acp_agents: HashMap<String, AcpAgentEntry>,
}

/// Result of evaluating a workspace's project configuration once.
///
/// `policy` was parsed from the same bytes that were hashed, so a turn that keeps
/// this value cannot be affected by later edits to the files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceTrust {
    pub workspace_root: String,
    pub state: WorkspaceTrustState,
    pub bundle_sha256: Option<String>,
    /// What applies to the next turn: the project policy if trusted, read-only if
    /// restricted, and nothing if the repository has no configuration.
    pub policy: ProjectPolicy,
    pub files: Vec<ProjectConfigFile>,
    pub notices: Vec<String>,
    /// MCP settings as written, trusted or not. Only for display; use `policy.mcp`.
    pub declared_mcp: ProjectMcp,
    key: Option<String>,
}

impl WorkspaceTrust {
    /// Reads, hashes, and parses the project configuration of `workspace_root` and
    /// compares it with the trusted hash in `store`.
    ///
    /// Every problem results in a restricted state; this never fails open.
    #[must_use]
    pub fn evaluate(store: &EventStore, workspace_root: &str) -> Self {
        Self::evaluate_in(store, workspace_root, dirs::home_dir().as_deref(), None)
    }

    /// Evaluates trust with explicit `home` (excluded from repository `.claude`/`.codex`)
    /// and optional `ancestor_stop` boundary (for isolated tests).
    #[must_use]
    pub fn evaluate_in(
        store: &EventStore,
        workspace_root: &str,
        home: Option<&Path>,
        ancestor_stop: Option<&Path>,
    ) -> Self {
        let root = Path::new(workspace_root);
        let mut trust = Self {
            workspace_root: workspace_root.to_string(),
            state: WorkspaceTrustState::NotRequired,
            bundle_sha256: None,
            policy: ProjectPolicy::default(),
            files: Vec::new(),
            notices: Vec::new(),
            declared_mcp: ProjectMcp::default(),
            key: None,
        };
        let bundle = match read_bundle(root, home, ancestor_stop) {
            Ok(None) => return trust,
            Ok(Some(bundle)) => bundle,
            Err(reason) => {
                trust.restrict(WorkspaceTrustState::Invalid);
                trust.notices.push(redact_secrets(&reason));
                return trust;
            }
        };
        let sha = bundle.sha256();
        trust.files = bundle.files_for_review();

        let parsed = workspace_key(root)
            .map_err(|err| err.to_string())
            .and_then(|key| bundle.parse().map(|parsed| (key, parsed)));
        let (key, (policy, notices)) = match parsed {
            Ok(parsed) => parsed,
            Err(reason) => {
                trust.restrict(WorkspaceTrustState::Invalid);
                trust.notices.push(redact_secrets(&reason));
                return trust;
            }
        };
        trust.declared_mcp = policy.mcp.clone();
        trust.notices = notices.into_iter().map(|n| redact_secrets(&n)).collect();

        match store.trusted_bundle(&key) {
            Ok(Some(trusted)) if trusted == sha => {
                trust.state = WorkspaceTrustState::Trusted;
                trust.policy = policy;
            }
            Ok(Some(_)) => trust.restrict(WorkspaceTrustState::Changed),
            Ok(None) => trust.restrict(WorkspaceTrustState::Untrusted),
            Err(err) => {
                trust.restrict(WorkspaceTrustState::Untrusted);
                trust
                    .notices
                    .push(redact_secrets(&format!("trust lookup failed: {err}")));
            }
        }
        trust.bundle_sha256 = Some(sha);
        trust.key = Some(key);
        trust
    }

    /// Trusts the configuration if its current hash equals `reviewed_sha256`, the
    /// hash of the contents the user was shown.
    pub fn grant(
        store: &EventStore,
        workspace_root: &str,
        reviewed_sha256: &str,
    ) -> Result<Self, String> {
        Self::grant_in(
            store,
            workspace_root,
            reviewed_sha256,
            dirs::home_dir().as_deref(),
            None,
        )
    }

    /// Grants trust using explicit `home` and `ancestor_stop` bounds.
    pub fn grant_in(
        store: &EventStore,
        workspace_root: &str,
        reviewed_sha256: &str,
        home: Option<&Path>,
        ancestor_stop: Option<&Path>,
    ) -> Result<Self, String> {
        let current = Self::evaluate_in(store, workspace_root, home, ancestor_stop);
        let (Some(key), Some(sha)) = (&current.key, &current.bundle_sha256) else {
            return Err(match current.state {
                WorkspaceTrustState::Invalid => format!(
                    "project configuration is invalid: {}",
                    current.notices.join("; ")
                ),
                _ => "this workspace has no project configuration to trust".to_string(),
            });
        };
        if sha != reviewed_sha256 {
            return Err(
                "project configuration changed since it was reviewed; review it again".to_string(),
            );
        }
        store
            .set_workspace_trust(key, workspace_root, Some(sha))
            .map_err(|err| err.to_string())?;
        Ok(Self::evaluate_in(
            store,
            workspace_root,
            home,
            ancestor_stop,
        ))
    }

    /// Withdraws trust from the workspace.
    pub fn revoke(store: &EventStore, workspace_root: &str) -> Result<Self, String> {
        let key = workspace_key(Path::new(workspace_root)).map_err(|err| err.to_string())?;
        store
            .set_workspace_trust(&key, workspace_root, None)
            .map_err(|err| err.to_string())?;
        Ok(Self::evaluate(store, workspace_root))
    }

    /// Converts to the wire event, with file contents only if `include_files`.
    #[must_use]
    pub fn to_event(&self, include_files: bool) -> ServerEvent {
        ServerEvent::WorkspaceTrustStatus {
            workspace_root: self.workspace_root.clone(),
            state: self.state,
            bundle_sha256: self.bundle_sha256.clone(),
            files: if include_files {
                self.files.clone()
            } else {
                Vec::new()
            },
            notices: self.notices.clone(),
        }
    }

    fn restrict(&mut self, state: WorkspaceTrustState) {
        self.state = state;
        self.policy = ProjectPolicy {
            overlay: PolicyOverlay::read_only(),
            hooks: HookSet::default(),
            lsp: ProjectLsp::default(),
            mcp: ProjectMcp::default(),
            acp_agents: HashMap::new(),
        };
    }
}

/// Returns the identity trust is keyed by: the canonical path as stored on disk.
///
/// Canonicalization resolves junctions, symlinks, 8.3 names, and letter case, and
/// the `\\?\` prefix is removed, so every spelling of a directory has one key.
/// The result is not lower-cased because Windows directories can be case-sensitive.
pub fn workspace_key(root: &Path) -> Result<String, CoreError> {
    let canonical = fs::canonicalize(root).map_err(|source| CoreError::Io {
        path: Some(root.to_path_buf()),
        source,
    })?;
    strip_windows_verbatim_prefix(canonical)
        .into_os_string()
        .into_string()
        .map_err(|_| CoreError::InvalidData("workspace path is not valid Unicode".to_string()))
}

/// Raw project files, read once and sorted by workspace-relative `/` label.
struct Bundle {
    files: Vec<(String, String)>,
}

struct BundleCollector {
    files: Vec<(String, String)>,
    total_bytes: u64,
    visited_entries: usize,
    max_visited_entries: usize,
}

impl BundleCollector {
    fn new(max_visited_entries: usize) -> Self {
        Self {
            files: Vec::new(),
            total_bytes: 0,
            visited_entries: 0,
            max_visited_entries,
        }
    }

    fn visit_entry(&mut self, label: &str) -> Result<(), String> {
        self.visited_entries += 1;
        if self.visited_entries > self.max_visited_entries {
            return Err(format!(
                "{label}: scanned more than {} directory entries in project configuration",
                self.max_visited_entries
            ));
        }
        Ok(())
    }

    fn push(&mut self, label: String, content: String) -> Result<(), String> {
        if self.files.len() >= MAX_FILES {
            return Err(format!(
                "{label}: more than {MAX_FILES} project configuration files"
            ));
        }
        let next_total = self.total_bytes.saturating_add(content.len() as u64);
        if next_total > MAX_TOTAL_BYTES {
            return Err(format!(
                "{label}: project configuration exceeds {} MiB total",
                MAX_TOTAL_BYTES / (1024 * 1024)
            ));
        }
        self.total_bytes = next_total;
        self.files.push((label, content));
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum FileMatch {
    MarkdownExt,
    SkillMd,
    Any,
}

impl FileMatch {
    fn matches(self, name: &str) -> bool {
        let case_insensitive = cfg!(any(windows, target_os = "macos"));
        match self {
            Self::MarkdownExt => {
                if case_insensitive {
                    name.to_ascii_lowercase().ends_with(".md")
                } else {
                    name.ends_with(".md")
                }
            }
            Self::SkillMd => {
                if case_insensitive {
                    name.eq_ignore_ascii_case("SKILL.md")
                } else {
                    name == "SKILL.md"
                }
            }
            Self::Any => true,
        }
    }
}

fn read_bundle(
    root: &Path,
    home: Option<&Path>,
    ancestor_stop: Option<&Path>,
) -> Result<Option<Bundle>, String> {
    read_bundle_with_limit(root, home, ancestor_stop, MAX_VISITED_ENTRIES)
}

fn read_bundle_with_limit(
    root: &Path,
    home: Option<&Path>,
    ancestor_stop: Option<&Path>,
    max_visited_entries: usize,
) -> Result<Option<Bundle>, String> {
    match fs::symlink_metadata(root) {
        Ok(_) => {}
        Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(None);
        }
        Err(err) => return Err(format!("workspace: {err}")),
    }

    let real_root = fs::canonicalize(root).map_err(|err| format!("workspace: {err}"))?;
    let real_home = home.and_then(|h| fs::canonicalize(h).ok());
    let real_stop = ancestor_stop.and_then(|s| fs::canonicalize(s).ok());

    let mut ancestors: Vec<(usize, PathBuf)> = Vec::new();
    for (depth, dir) in real_root.ancestors().enumerate() {
        if let Some(stop) = &real_stop
            && !dir.starts_with(stop)
        {
            break;
        }
        ancestors.push((depth, dir.to_path_buf()));
    }

    let mut git_root_depth: Option<usize> = None;
    for (depth, dir) in &ancestors {
        match fs::symlink_metadata(dir.join(".git")) {
            Ok(_) => {
                git_root_depth = Some(*depth);
                break;
            }
            Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(err) => return Err(format!(".git: {err}")),
        }
    }
    let max_repo_depth = git_root_depth.unwrap_or(0);
    let repo_root = &ancestors[max_repo_depth].1;

    let mut collector = BundleCollector::new(max_visited_entries);

    // Workspace-only Zeal configuration; links may point anywhere inside the
    // enclosing Git repository (or workspace if there is none).
    check_container_dir(&real_root, ".zeal", ".zeal", repo_root)?;
    for name in ["config.toml", "hooks.toml"] {
        let rel = Path::new(".zeal").join(name);
        let label = format!(".zeal/{name}");
        if let Some(content) = read_contained_file(&real_root, &rel, &label, repo_root)? {
            collector.push(label, content)?;
        }
    }
    walk_contained_dir(
        &mut collector,
        &real_root,
        &Path::new(".zeal").join("skills"),
        ".zeal/skills",
        repo_root,
        FileMatch::SkillMd,
    )?;

    // Workspace and enclosing Git repository ancestors for the external agents.
    for (depth, dir) in ancestors.iter().take(max_repo_depth + 1) {
        if real_home.as_deref() == Some(dir.as_path()) {
            continue;
        }
        let prefix = "../".repeat(*depth);
        check_container_dir(dir, ".claude", &format!("{prefix}.claude"), repo_root)?;
        check_container_dir(dir, ".codex", &format!("{prefix}.codex"), repo_root)?;

        if *depth == 0 {
            for name in ["settings.json", "settings.local.json"] {
                let rel = Path::new(".claude").join(name);
                let label = format!(".claude/{name}");
                if let Some(content) = read_contained_file(dir, &rel, &label, repo_root)? {
                    collector.push(label, content)?;
                }
            }
        }

        walk_contained_dir(
            &mut collector,
            dir,
            &Path::new(".claude").join("commands"),
            &format!("{prefix}.claude/commands"),
            repo_root,
            FileMatch::MarkdownExt,
        )?;
        walk_contained_dir(
            &mut collector,
            dir,
            &Path::new(".claude").join("agents"),
            &format!("{prefix}.claude/agents"),
            repo_root,
            FileMatch::MarkdownExt,
        )?;
        walk_contained_dir(
            &mut collector,
            dir,
            &Path::new(".claude").join("skills"),
            &format!("{prefix}.claude/skills"),
            repo_root,
            FileMatch::SkillMd,
        )?;

        for name in ["config.toml", "hooks.json"] {
            let rel = Path::new(".codex").join(name);
            let label = format!("{prefix}.codex/{name}");
            if let Some(content) = read_contained_file(dir, &rel, &label, repo_root)? {
                collector.push(label, content)?;
            }
        }
        walk_contained_dir(
            &mut collector,
            dir,
            &Path::new(".codex").join("rules"),
            &format!("{prefix}.codex/rules"),
            repo_root,
            FileMatch::Any,
        )?;

        for (container, names) in ACP_AGENT_FILES {
            check_container_dir(dir, container, &format!("{prefix}{container}"), repo_root)?;
            for name in *names {
                let rel = Path::new(container).join(name);
                let label = format!("{prefix}{container}/{name}");
                if let Some(content) = read_contained_file(dir, &rel, &label, repo_root)? {
                    collector.push(label, content)?;
                }
            }
        }
        for (container, matcher, names) in ACP_AGENT_DIRS {
            for name in *names {
                walk_contained_dir(
                    &mut collector,
                    dir,
                    &Path::new(container).join(name),
                    &format!("{prefix}{container}/{name}"),
                    repo_root,
                    *matcher,
                )?;
            }
        }
    }

    // Single files in the workspace and every parent up to the filesystem root.
    // Inside the enclosing Git repository, links may point anywhere in `repo_root`;
    // above the Git root, a link must stay in its own directory.
    for (depth, dir) in &ancestors {
        let prefix = "../".repeat(*depth);
        let boundary = if *depth <= max_repo_depth {
            repo_root
        } else {
            dir.as_path()
        };
        for name in FILES_IN_ALL_PARENTS {
            let label = format!("{prefix}{name}");
            if let Some(content) = read_contained_file(dir, Path::new(name), &label, boundary)? {
                collector.push(label, content)?;
            }
        }
    }

    if collector.files.is_empty() {
        return Ok(None);
    }
    collector.files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Some(Bundle {
        files: collector.files,
    }))
}

fn check_container_dir(
    base_dir: &Path,
    dir_name: &str,
    label: &str,
    boundary: &Path,
) -> Result<(), String> {
    let path = base_dir.join(dir_name);
    match fs::symlink_metadata(&path) {
        Ok(_) => {
            let real = fs::canonicalize(&path).map_err(|err| format!("{label}: {err}"))?;
            if !real.starts_with(boundary) {
                return Err(format!("{label}: resolves outside the workspace"));
            }
            Ok(())
        }
        Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(()),
        Err(err) => Err(format!("{label}: {err}")),
    }
}

fn read_contained_file(
    base_dir: &Path,
    rel_path: &Path,
    label: &str,
    boundary: &Path,
) -> Result<Option<String>, String> {
    let path = base_dir.join(rel_path);
    match fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(None);
        }
        Err(err) => return Err(format!("{label}: {err}")),
    }
    let real = fs::canonicalize(&path).map_err(|err| format!("{label}: {err}"))?;
    if !real.starts_with(boundary) {
        return Err(format!("{label}: resolves outside the workspace"));
    }
    read_bounded_utf8(&real, label).map(Some)
}

fn walk_contained_dir(
    collector: &mut BundleCollector,
    base_dir: &Path,
    rel_dir: &Path,
    label_prefix: &str,
    boundary: &Path,
    matcher: FileMatch,
) -> Result<(), String> {
    let dir_path = base_dir.join(rel_dir);
    match fs::symlink_metadata(&dir_path) {
        Ok(meta) => {
            if !is_link(&meta) && meta.is_file() {
                // A plain file where a directory is expected has no effect in the CLIs.
                return Ok(());
            }
        }
        Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(());
        }
        Err(err) => return Err(format!("{label_prefix}: {err}")),
    }
    let real_dir = fs::canonicalize(&dir_path).map_err(|err| format!("{label_prefix}: {err}"))?;
    if !real_dir.starts_with(boundary) {
        return Err(format!("{label_prefix}: resolves outside the workspace"));
    }
    let target_meta = fs::metadata(&real_dir).map_err(|err| format!("{label_prefix}: {err}"))?;
    if !target_meta.is_dir() {
        return Ok(());
    }
    let mut visited = HashSet::new();
    visited.insert(real_dir.clone());
    walk_recursive(
        collector,
        &real_dir,
        label_prefix,
        boundary,
        matcher,
        0,
        &mut visited,
    )
}

fn walk_recursive(
    collector: &mut BundleCollector,
    cur_dir: &Path,
    label_prefix: &str,
    boundary: &Path,
    matcher: FileMatch,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
) -> Result<(), String> {
    if depth > MAX_WALK_DEPTH {
        return Err(format!(
            "{label_prefix}: directory nesting exceeds {MAX_WALK_DEPTH} levels"
        ));
    }
    let read_dir = fs::read_dir(cur_dir).map_err(|err| format!("{label_prefix}: {err}"))?;
    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    for entry in read_dir {
        collector.visit_entry(label_prefix)?;
        let entry = entry.map_err(|err| format!("{label_prefix}: {err}"))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| format!("{label_prefix}: entry name is not valid Unicode"))?;
        entries.push((name, entry.path()));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, path) in entries {
        let entry_label = format!("{label_prefix}/{name}");
        let meta = fs::symlink_metadata(&path).map_err(|err| format!("{entry_label}: {err}"))?;
        if is_link(&meta) {
            let real_target =
                fs::canonicalize(&path).map_err(|err| format!("{entry_label}: {err}"))?;
            if !real_target.starts_with(boundary) {
                return Err(format!("{entry_label}: resolves outside the workspace"));
            }
            let target_meta =
                fs::metadata(&real_target).map_err(|err| format!("{entry_label}: {err}"))?;
            if target_meta.is_dir() {
                if !visited.insert(real_target.clone()) {
                    return Err(format!("{entry_label}: symlink loop"));
                }
                let res = walk_recursive(
                    collector,
                    &real_target,
                    &entry_label,
                    boundary,
                    matcher,
                    depth + 1,
                    visited,
                );
                visited.remove(&real_target);
                res?;
            } else if target_meta.is_file() && matcher.matches(&name) {
                let content = read_bounded_utf8(&real_target, &entry_label)?;
                collector.push(entry_label, content)?;
            }
        } else if meta.is_dir() {
            let real_sub =
                fs::canonicalize(&path).map_err(|err| format!("{entry_label}: {err}"))?;
            if !visited.insert(real_sub.clone()) {
                return Err(format!("{entry_label}: directory loop"));
            }
            let res = walk_recursive(
                collector,
                &real_sub,
                &entry_label,
                boundary,
                matcher,
                depth + 1,
                visited,
            );
            visited.remove(&real_sub);
            res?;
        } else if meta.is_file() && matcher.matches(&name) {
            let content = read_bounded_utf8(&path, &entry_label)?;
            collector.push(entry_label, content)?;
        }
    }
    Ok(())
}

fn read_bounded_utf8(path: &Path, label: &str) -> Result<String, String> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|err| format!("{label}: {err}"))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(format!(
            "{label}: larger than {} KiB",
            MAX_FILE_BYTES / 1024
        ));
    }
    String::from_utf8(bytes).map_err(|_| format!("{label}: not valid UTF-8"))
}

#[cfg(windows)]
pub(crate) fn is_link(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
pub(crate) fn is_link(meta: &Metadata) -> bool {
    meta.file_type().is_symlink()
}

impl Bundle {
    fn sha256(&self) -> String {
        let mut input = BUNDLE_DOMAIN.to_string();
        for (label, content) in &self.files {
            let digest = sha256_hex(content.as_bytes());
            input.push_str(&format!("\n{}:{label}={digest}", label.len()));
        }
        sha256_hex(input.as_bytes())
    }

    fn files_for_review(&self) -> Vec<ProjectConfigFile> {
        self.files
            .iter()
            .map(|(path, content)| ProjectConfigFile {
                path: path.clone(),
                content: if path.trim_start_matches("../") == SECRET_AGENT_FILE {
                    "(not shown: this file can hold secrets)".to_string()
                } else {
                    content.clone()
                },
            })
            .collect()
    }

    fn get(&self, label: &str) -> Option<&str> {
        self.files
            .iter()
            .find(|(path, _)| path == label)
            .map(|(_, content)| content.as_str())
    }

    fn parse(&self) -> Result<(ProjectPolicy, Vec<String>), String> {
        let mut notices = Vec::new();
        let (overlay, lsp, mcp, acp_agents) = match self.get(".zeal/config.toml") {
            Some(text) => {
                let raw: RawProjectConfig = toml::from_str(text).map_err(|err| {
                    let reason =
                        zeal_mcp::config::describe_toml_error(text, err.message(), err.span());
                    format!(".zeal/config.toml: {reason}")
                })?;
                for key in raw.other.keys() {
                    notices.push(format!(
                        ".zeal/config.toml: [{key}] is ignored; projects can only configure [permissions], [lsp], [mcp], and [acp]"
                    ));
                }
                for (name, server) in &raw.lsp.servers {
                    validate_lsp_server(name, server)
                        .map_err(|err| format!(".zeal/config.toml: {err}"))?;
                    let cmd_display = if server.command.is_empty() && name == "rust" {
                        "rust-analyzer".to_string()
                    } else {
                        server.command.join(" ")
                    };
                    notices.push(format!(
                        ".zeal/config.toml: [lsp] starts '{cmd_display}' as the '{name}' language server"
                    ));
                }
                if raw.lsp.run_project_code == Some(true) {
                    notices.push(
                        ".zeal/config.toml: [lsp] lets language servers run this repository's build scripts and macros without asking"
                            .to_string(),
                    );
                }
                crate::permissions::validate_mcp_denylist(&raw.permissions.mcp_denylist)
                    .map_err(|err| format!(".zeal/config.toml: [permissions] {err}"))?;
                let mut has_mcp_command = false;
                for (name, server) in &raw.mcp.servers {
                    zeal_mcp::config::validate(name, server, Origin::Project)
                        .map_err(|err| format!(".zeal/config.toml: {err}"))?;
                    if !server.command.is_empty() {
                        has_mcp_command = true;
                        let cmd_display = server.command.join(" ");
                        notices.push(format!(
                            ".zeal/config.toml: [mcp] starts '{cmd_display}' as MCP server '{name}'"
                        ));
                    } else if let Some(raw_url) = server.url.as_deref() {
                        let host = zeal_mcp::config::url_host(raw_url);
                        notices.push(format!(
                            ".zeal/config.toml: [mcp] connects to {host} as MCP server '{name}'"
                        ));
                    }
                    let mut passed_vars: BTreeSet<&str> = BTreeSet::new();
                    for vref in server
                        .env_from
                        .values()
                        .chain(server.headers_from.values())
                        .chain(server.bearer_from.iter())
                    {
                        if let ValueRef::Env(var) = vref {
                            passed_vars.insert(var.as_str());
                        }
                    }
                    for var in passed_vars {
                        notices.push(format!(".zeal/config.toml: [mcp] passes {var} to it"));
                    }
                }
                if has_mcp_command {
                    notices.push(
                        ".zeal/config.toml: [mcp] programs and scripts that these commands run are not part of this review"
                            .to_string(),
                    );
                }
                (
                    raw.permissions.into_overlay(),
                    raw.lsp,
                    raw.mcp,
                    raw.acp.agents,
                )
            }
            None => (
                PolicyOverlay::default(),
                ProjectLsp::default(),
                ProjectMcp::default(),
                HashMap::new(),
            ),
        };
        let hooks = match self.get(".zeal/hooks.toml") {
            Some(text) => HookSet::parse(text, HookSource::Project)
                .map_err(|err| format!(".zeal/hooks.toml: {err}"))?,
            None => HookSet::default(),
        };
        Ok((
            ProjectPolicy {
                overlay,
                hooks,
                lsp,
                mcp,
                acp_agents,
            },
            notices,
        ))
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawProjectAcp {
    agents: HashMap<String, AcpAgentEntry>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawProjectConfig {
    permissions: RawProjectPermissions,
    lsp: ProjectLsp,
    mcp: ProjectMcp,
    acp: RawProjectAcp,
    #[serde(flatten)]
    other: toml::Table,
}

/// Unknown keys are errors so that a misspelled restriction is never dropped silently.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawProjectPermissions {
    default_mode: Option<RawMode>,
    shell_allowlist: Option<Vec<String>>,
    shell_denylist: Vec<String>,
    extra_protected_globs: Vec<String>,
    mcp_denylist: Vec<String>,
}

/// Accepts `"plan"` as well as the `{ type = "plan" }` form of the global config.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(untagged)]
enum RawMode {
    Name(RawModeName),
    Table(AutonomyMode),
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RawModeName {
    Plan,
    Supervised,
    AutoWorkspace,
    Yolo,
}

impl RawProjectPermissions {
    fn into_overlay(self) -> PolicyOverlay {
        PolicyOverlay {
            max_mode: self.default_mode.map(|mode| match mode {
                RawMode::Table(mode) => mode,
                RawMode::Name(RawModeName::Plan) => AutonomyMode::Plan,
                RawMode::Name(RawModeName::Supervised) => AutonomyMode::Supervised,
                RawMode::Name(RawModeName::AutoWorkspace) => AutonomyMode::AutoWorkspace,
                RawMode::Name(RawModeName::Yolo) => AutonomyMode::Yolo,
            }),
            shell_allowlist: self.shell_allowlist,
            shell_denylist: self.shell_denylist,
            extra_protected_globs: self.extra_protected_globs,
            mcp_denylist: self.mcp_denylist,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_scan_fails_closed_when_total_visited_entries_exceeds_limit() {
        assert_eq!(MAX_VISITED_ENTRIES, 20_000);
        let dir = tempfile::TempDir::new().expect("tempdir");
        let root = dir.path();
        let commands = root.join(".claude").join("commands");
        let rules = root.join(".codex").join("rules");
        fs::create_dir_all(&commands).expect("mkdir commands");
        fs::create_dir_all(&rules).expect("mkdir rules");

        // 6 non-matching files in .claude/commands + 5 files in .codex/rules = 11 entries total.
        for i in 0..6 {
            fs::write(commands.join(format!("ignored-{i}.txt")), "noop").expect("write");
        }
        for i in 0..5 {
            fs::write(rules.join(format!("rule-{i}.txt")), "allow").expect("write");
        }

        let err = read_bundle_with_limit(root, None, Some(root), 10)
            .err()
            .expect("11 visited entries must fail with limit 10");
        assert!(
            err.contains("10"),
            "error notice must mention the entry limit: {err}"
        );

        let ok = read_bundle_with_limit(root, None, Some(root), 11);
        assert!(
            ok.is_ok(),
            "11 visited entries must pass with limit 11: {:?}",
            ok.err()
        );
    }
}
