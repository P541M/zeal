//! Hierarchical project instruction discovery (`AGENTS.md`, `CLAUDE.md`,
//! `.zeal/rules/*.md`) and `SKILL.md` progressive-disclosure loader.

use crate::CoreError;
use crate::permissions::strip_windows_verbatim_prefix;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use zeal_protocol::{ExtensionScope, SkillInfo, SkillState};

/// Maximum total bytes of instruction content rendered into the system prompt.
const MAX_INSTRUCTION_BYTES: usize = 64 * 1024;

/// Maximum accepted size of a single `SKILL.md` file.
const MAX_SKILL_BYTES: u64 = 64 * 1024;

/// Maximum accepted character length of a skill `name`.
const MAX_SKILL_NAME_CHARS: usize = 64;

/// Maximum accepted character length of a single-line skill `description`.
const MAX_SKILL_DESC_CHARS: usize = 1024;

/// Sources considered when discovering or listing `SKILL.md` entries.
pub struct SkillSources<'a> {
    pub workspace_root: &'a Path,
    pub config_dir: &'a Path,
    pub plugin_dirs: &'a [(String, PathBuf)],
    pub project_allowed: bool,
}

/// A discovered project instruction file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstructionFile {
    pub source: PathBuf,
    pub content: String,
}

/// Progressive-disclosure metadata for a discovered `SKILL.md` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillMeta {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub scope: String,
}

/// Discovered project instructions and skill catalog for a session workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectContext {
    pub instructions: Vec<InstructionFile>,
    pub skills: Vec<SkillMeta>,
    /// `SKILL.md` text by skill name, kept from discovery so that the size, location and
    /// trust checks made there hold for what the model gets.
    skill_bodies: HashMap<String, String>,
}

impl ProjectContext {
    /// Discovers instruction files and `SKILL.md` metadata from `workspace_root`
    /// and `config_dir` in deterministic precedence order (no plugins, project skills allowed).
    pub fn discover(workspace_root: &Path, config_dir: &Path) -> Result<Self, CoreError> {
        Self::discover_with(&SkillSources {
            workspace_root,
            config_dir,
            plugin_dirs: &[],
            project_allowed: true,
        })
    }

    /// Discovers instruction files and `SKILL.md` metadata using explicit `sources`
    /// (global > plugin > project precedence; project skills require `project_allowed`).
    pub fn discover_with(sources: &SkillSources<'_>) -> Result<Self, CoreError> {
        let workspace_root = sources.workspace_root;
        let mut instructions = Vec::new();

        for name in ["AGENTS.md", "CLAUDE.md"] {
            let path = workspace_root.join(name);
            if let Some(content) = read_optional_utf8(&path)? {
                instructions.push(InstructionFile {
                    source: path,
                    content,
                });
            }
        }

        let rules_dir = workspace_root.join(".zeal").join("rules");
        if rules_dir.is_dir() {
            let mut rule_paths = Vec::new();
            for entry in std::fs::read_dir(&rules_dir).map_err(|source| CoreError::Io {
                path: Some(rules_dir.clone()),
                source,
            })? {
                let entry = entry.map_err(|source| CoreError::Io {
                    path: Some(rules_dir.clone()),
                    source,
                })?;
                let path = entry.path();
                if path.is_file()
                    && path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
                {
                    rule_paths.push(path);
                }
            }
            rule_paths.sort();
            for path in rule_paths {
                if let Some(content) = read_optional_utf8(&path)? {
                    instructions.push(InstructionFile {
                        source: path,
                        content,
                    });
                }
            }
        }

        let (found, _) = scan_skills(sources);
        let skill_bodies = found
            .iter()
            .map(|(skill, body)| (skill.name.clone(), body.clone()))
            .collect();
        let mut skills: Vec<SkillMeta> = found.into_iter().map(|(skill, _)| skill).collect();
        skills.sort_by(|a, b| a.name.cmp(&b.name));

        Ok(Self {
            instructions,
            skills,
            skill_bodies,
        })
    }

    /// Renders the system prompt containing project instructions and ONLY the
    /// progressive-disclosure skill catalog (never full `SKILL.md` bodies).
    #[must_use]
    pub fn render_system_prompt(&self, workspace_root: &Path) -> String {
        let mut out = String::new();
        out.push_str("You are Zeal, a precise local-first coding agent.\n");
        out.push_str(&format!("Workspace root: {}\n", workspace_root.display()));
        out.push_str(
            "Use the provided tools carefully. Always read files before editing and pass expected_sha256 when possible.\n",
        );

        if !self.instructions.is_empty() {
            out.push_str("\n## Project Instructions\n");
            let mut remaining = MAX_INSTRUCTION_BYTES;
            for file in &self.instructions {
                if remaining == 0 {
                    out.push_str("\n[additional instructions truncated]\n");
                    break;
                }
                let rel = file
                    .source
                    .strip_prefix(workspace_root)
                    .unwrap_or(&file.source);
                let header = format!("\n### {}\n", rel.display());
                out.push_str(&header);
                let body = file.content.trim();
                if body.len() <= remaining {
                    out.push_str(body);
                    out.push('\n');
                    remaining = remaining.saturating_sub(body.len());
                } else {
                    let mut end = remaining;
                    while end > 0 && !body.is_char_boundary(end) {
                        end -= 1;
                    }
                    out.push_str(&body[..end]);
                    out.push_str("\n[instruction truncated]\n");
                    remaining = 0;
                }
            }
        }

        if !self.skills.is_empty() {
            out.push_str("\n## Available Skills (Progressive Disclosure)\n");
            out.push_str(
                "Call the `load_skill` tool with the exact skill `name` to read its full instructions before applying it.\n",
            );
            for skill in &self.skills {
                out.push_str(&format!("- `{}`: {}\n", skill.name, skill.description));
            }
        }

        out
    }

    /// Returns the full `SKILL.md` text of a discovered skill by exact name.
    #[must_use]
    pub fn load_skill_body(&self, name: &str) -> Option<&str> {
        self.skill_bodies.get(name).map(String::as_str)
    }
}

/// Every skill found across global, plugin, and project scopes, including those
/// shadowed, untrusted, or invalid (spec §4).
#[must_use]
pub fn list_skills(sources: &SkillSources<'_>) -> Vec<SkillInfo> {
    scan_skills(sources).1
}

fn scan_skills(sources: &SkillSources<'_>) -> (Vec<(SkillMeta, String)>, Vec<SkillInfo>) {
    let real_ws = fs::canonicalize(sources.workspace_root)
        .ok()
        .map(strip_windows_verbatim_prefix);

    let mut skill_roots: Vec<(PathBuf, ExtensionScope, String)> = Vec::new();
    skill_roots.push((
        sources.config_dir.join("skills"),
        ExtensionScope::Global,
        "global".to_string(),
    ));
    for (plugin_id, dir) in sources.plugin_dirs {
        skill_roots.push((
            dir.clone(),
            ExtensionScope::Plugin,
            format!("plugin:{plugin_id}"),
        ));
    }
    skill_roots.push((
        sources.workspace_root.join(".zeal").join("skills"),
        ExtensionScope::Project,
        "project:.zeal".to_string(),
    ));
    skill_roots.push((
        sources.workspace_root.join(".agents").join("skills"),
        ExtensionScope::Project,
        "project:.agents".to_string(),
    ));
    skill_roots.push((
        sources.workspace_root.join(".claude").join("skills"),
        ExtensionScope::Project,
        "project:.claude".to_string(),
    ));

    let mut seen_names = HashSet::new();
    let mut active = Vec::new();
    let mut all = Vec::new();

    for (dir, scope, meta_scope) in skill_roots {
        if !dir.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut child_dirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        child_dirs.sort();

        for child in child_dirs {
            let skill_file = child.join("SKILL.md");
            match fs::symlink_metadata(&skill_file) {
                Ok(meta) if !meta.is_dir() => {}
                _ => continue,
            }

            let fallback_name = child
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown")
                .to_string();
            let path_str = skill_file.display().to_string();
            let bytes = fs::metadata(&skill_file).map(|m| m.len()).unwrap_or(0);

            // Project skills must resolve inside the workspace before any bytes are read.
            if scope == ExtensionScope::Project {
                let inside = match (&real_ws, fs::canonicalize(&skill_file)) {
                    (Some(ws), Ok(real_skill)) => {
                        let real_skill = strip_windows_verbatim_prefix(real_skill);
                        path_inside_workspace(&real_skill, ws)
                    }
                    _ => false,
                };
                if !inside {
                    all.push(SkillInfo {
                        name: fallback_name,
                        description: String::new(),
                        scope,
                        path: path_str,
                        bytes,
                        state: SkillState::Invalid,
                        detail: Some("skill resolves outside the workspace".to_string()),
                    });
                    continue;
                }
            }

            let raw = match read_bounded_skill_utf8(&skill_file) {
                Ok(text) => text,
                Err(reason) => {
                    all.push(SkillInfo {
                        name: fallback_name,
                        description: String::new(),
                        scope,
                        path: path_str,
                        bytes,
                        state: SkillState::Invalid,
                        detail: Some(reason),
                    });
                    continue;
                }
            };

            let Some((name, raw_description)) = parse_skill_frontmatter(&raw) else {
                all.push(SkillInfo {
                    name: fallback_name,
                    description: String::new(),
                    scope,
                    path: path_str,
                    bytes,
                    state: SkillState::Invalid,
                    detail: Some(
                        "missing or malformed frontmatter (requires name and description)"
                            .to_string(),
                    ),
                });
                continue;
            };

            let description: String = raw_description
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");

            if name.is_empty()
                || name.chars().count() > MAX_SKILL_NAME_CHARS
                || name.chars().any(char::is_control)
            {
                all.push(SkillInfo {
                    name: fallback_name,
                    description: String::new(),
                    scope,
                    path: path_str,
                    bytes,
                    state: SkillState::Invalid,
                    detail: Some(format!(
                        "skill name must be 1 to {MAX_SKILL_NAME_CHARS} printable characters"
                    )),
                });
                continue;
            }

            if description.is_empty()
                || description.chars().count() > MAX_SKILL_DESC_CHARS
                || description.chars().any(char::is_control)
            {
                all.push(SkillInfo {
                    name,
                    description: String::new(),
                    scope,
                    path: path_str,
                    bytes,
                    state: SkillState::Invalid,
                    detail: Some(format!(
                        "skill description must be 1 to {MAX_SKILL_DESC_CHARS} single-line characters"
                    )),
                });
                continue;
            }

            if scope == ExtensionScope::Project && !sources.project_allowed {
                all.push(SkillInfo {
                    name,
                    description,
                    scope,
                    path: path_str,
                    bytes,
                    state: SkillState::Untrusted,
                    detail: Some("workspace trust required".to_string()),
                });
                continue;
            }

            if seen_names.insert(name.to_lowercase()) {
                let meta = SkillMeta {
                    name: name.clone(),
                    description: description.clone(),
                    path: skill_file,
                    scope: meta_scope.clone(),
                };
                active.push((meta, raw));
                all.push(SkillInfo {
                    name,
                    description,
                    scope,
                    path: path_str,
                    bytes,
                    state: SkillState::Active,
                    detail: None,
                });
            } else {
                all.push(SkillInfo {
                    name,
                    description,
                    scope,
                    path: path_str,
                    bytes,
                    state: SkillState::Shadowed,
                    detail: Some("shadowed by higher-precedence skill".to_string()),
                });
            }
        }
    }

    (active, all)
}

fn read_bounded_skill_utf8(path: &Path) -> Result<String, String> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_SKILL_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|err| format!("failed to read skill: {err}"))?;
    if bytes.len() as u64 > MAX_SKILL_BYTES {
        return Err(format!("skill file exceeds {} KiB", MAX_SKILL_BYTES / 1024));
    }
    String::from_utf8(bytes).map_err(|_| "skill file is not valid UTF-8".to_string())
}

fn path_inside_workspace(path: &Path, workspace: &Path) -> bool {
    #[cfg(windows)]
    {
        let p_comps: Vec<_> = path.components().collect();
        let w_comps: Vec<_> = workspace.components().collect();
        if p_comps.len() < w_comps.len() {
            return false;
        }
        p_comps.iter().zip(w_comps.iter()).all(|(pc, wc)| {
            pc.as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&wc.as_os_str().to_string_lossy())
        })
    }
    #[cfg(not(windows))]
    {
        path.starts_with(workspace)
    }
}

fn read_optional_utf8(path: &Path) -> Result<Option<String>, CoreError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) if err.kind() == ErrorKind::InvalidData => Ok(None),
        Err(source) => Err(CoreError::Io {
            path: Some(path.to_path_buf()),
            source,
        }),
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
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].trim().to_string()
    } else {
        s.to_string()
    }
}
