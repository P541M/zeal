//! Workspace Trust: hash-pinned activation of repo-local configuration (D19).

use crate::CoreError;
use crate::hooks::{HookSet, HookSource};
use crate::permissions::{PolicyOverlay, strip_windows_verbatim_prefix};
use crate::store::EventStore;
use serde::Deserialize;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use zeal_protocol::{AutonomyMode, ProjectConfigFile, ServerEvent, WorkspaceTrustState};
use zeal_tools::sha256_hex;

/// Largest accepted `.zeal/config.toml` or `.zeal/hooks.toml`.
const MAX_FILE_BYTES: u64 = 256 * 1024;

/// Prefix of the bundle hash input, so the format can change without collisions.
const BUNDLE_DOMAIN: &str = "zeal-trust-v1";

/// Repo-local files covered by trust, in hash order.
const PROJECT_FILES: [&str; 2] = ["config.toml", "hooks.toml"];

/// Configuration a trusted repository contributes to a turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectPolicy {
    pub overlay: PolicyOverlay,
    pub hooks: HookSet,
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
    key: Option<String>,
}

impl WorkspaceTrust {
    /// Reads, hashes, and parses the project configuration of `workspace_root` and
    /// compares it with the trusted hash in `store`.
    ///
    /// Every problem results in a restricted state; this never fails open.
    #[must_use]
    pub fn evaluate(store: &EventStore, workspace_root: &str) -> Self {
        let root = Path::new(workspace_root);
        let mut trust = Self {
            workspace_root: workspace_root.to_string(),
            state: WorkspaceTrustState::NotRequired,
            bundle_sha256: None,
            policy: ProjectPolicy::default(),
            files: Vec::new(),
            notices: Vec::new(),
            key: None,
        };
        let bundle = match read_bundle(root) {
            Ok(None) => return trust,
            Ok(Some(bundle)) => bundle,
            Err(reason) => {
                trust.restrict(WorkspaceTrustState::Invalid);
                trust.notices.push(reason);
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
                trust.notices.push(reason);
                return trust;
            }
        };
        trust.notices = notices;

        match store.trusted_bundle(&key) {
            Ok(Some(trusted)) if trusted == sha => {
                trust.state = WorkspaceTrustState::Trusted;
                trust.policy = policy;
            }
            Ok(Some(_)) => trust.restrict(WorkspaceTrustState::Changed),
            Ok(None) => trust.restrict(WorkspaceTrustState::Untrusted),
            Err(err) => {
                trust.restrict(WorkspaceTrustState::Untrusted);
                trust.notices.push(format!("trust lookup failed: {err}"));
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
        let current = Self::evaluate(store, workspace_root);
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
        Ok(Self::evaluate(store, workspace_root))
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

/// Raw project files, read exactly once.
struct Bundle {
    /// Contents in `PROJECT_FILES` order; `None` if the file does not exist.
    files: [Option<String>; 2],
}

fn read_bundle(root: &Path) -> Result<Option<Bundle>, String> {
    let mut files = [None, None];
    for (slot, name) in files.iter_mut().zip(PROJECT_FILES) {
        *slot = read_project_file(root, name)?;
    }
    if files.iter().all(Option::is_none) {
        return Ok(None);
    }
    Ok(Some(Bundle { files }))
}

fn read_project_file(root: &Path, name: &str) -> Result<Option<String>, String> {
    let path = root.join(".zeal").join(name);
    let label = format!(".zeal/{name}");
    match fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(None);
        }
        Err(err) => return Err(format!("{label}: {err}")),
    }
    let (real_root, real): (PathBuf, PathBuf) = fs::canonicalize(root)
        .and_then(|r| Ok((r, fs::canonicalize(&path)?)))
        .map_err(|err| format!("{label}: {err}"))?;
    if !real.starts_with(&real_root) {
        return Err(format!("{label}: resolves outside the workspace"));
    }
    let mut bytes = Vec::new();
    File::open(&real)
        .and_then(|file| file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|err| format!("{label}: {err}"))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(format!(
            "{label}: larger than {} KiB",
            MAX_FILE_BYTES / 1024
        ));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| format!("{label}: not valid UTF-8"))
}

impl Bundle {
    fn sha256(&self) -> String {
        let mut input = BUNDLE_DOMAIN.to_string();
        for (name, file) in PROJECT_FILES.iter().zip(&self.files) {
            // An absent file and an empty file must not hash alike.
            let digest = match file {
                Some(content) => sha256_hex(content.as_bytes()),
                None => "absent".to_string(),
            };
            input.push_str(&format!("\n{name}={digest}"));
        }
        sha256_hex(input.as_bytes())
    }

    fn files_for_review(&self) -> Vec<ProjectConfigFile> {
        PROJECT_FILES
            .iter()
            .zip(&self.files)
            .filter_map(|(name, file)| {
                file.as_ref().map(|content| ProjectConfigFile {
                    path: format!(".zeal/{name}"),
                    content: content.clone(),
                })
            })
            .collect()
    }

    fn parse(&self) -> Result<(ProjectPolicy, Vec<String>), String> {
        let [config, hooks] = &self.files;
        let mut notices = Vec::new();
        let overlay = match config {
            Some(text) => {
                let raw: RawProjectConfig =
                    toml::from_str(text).map_err(|err| format!(".zeal/config.toml: {err}"))?;
                for key in raw.other.keys() {
                    notices.push(format!(
                        ".zeal/config.toml: [{key}] is ignored; projects can only tighten [permissions]"
                    ));
                }
                raw.permissions.into_overlay()
            }
            None => PolicyOverlay::default(),
        };
        let hooks = match hooks {
            Some(text) => HookSet::parse(text, HookSource::Project)
                .map_err(|err| format!(".zeal/hooks.toml: {err}"))?,
            None => HookSet::default(),
        };
        Ok((ProjectPolicy { overlay, hooks }, notices))
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawProjectConfig {
    permissions: RawProjectPermissions,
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
        }
    }
}
