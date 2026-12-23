//! Hierarchical project instruction discovery (`AGENTS.md`, `CLAUDE.md`,
//! `.zeal/rules/*.md`) and `SKILL.md` progressive-disclosure loader.

use crate::CoreError;
use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Maximum total bytes of instruction content rendered into the system prompt.
const MAX_INSTRUCTION_BYTES: usize = 64 * 1024;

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
}

impl ProjectContext {
    /// Discovers instruction files and `SKILL.md` metadata from `workspace_root`
    /// and `config_dir` in deterministic precedence order.
    pub fn discover(workspace_root: &Path, config_dir: &Path) -> Result<Self, CoreError> {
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

        // Project skills override global skills sharing the same name.
        let skill_roots = [
            (workspace_root.join(".zeal").join("skills"), "project:.zeal"),
            (
                workspace_root.join(".agents").join("skills"),
                "project:.agents",
            ),
            (
                workspace_root.join(".claude").join("skills"),
                "project:.claude",
            ),
            (config_dir.join("skills"), "global"),
        ];

        let mut seen_names = HashSet::new();
        let mut skills = Vec::new();
        for (dir, scope) in skill_roots {
            if !dir.is_dir() {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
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
                if !skill_file.is_file() {
                    continue;
                }
                let Some(raw) = read_optional_utf8(&skill_file).ok().flatten() else {
                    continue;
                };
                let Some((name, description)) = parse_skill_frontmatter(&raw) else {
                    continue;
                };
                if seen_names.insert(name.clone()) {
                    skills.push(SkillMeta {
                        name,
                        description,
                        path: skill_file,
                        scope: scope.to_string(),
                    });
                }
            }
        }
        skills.sort_by(|a, b| a.name.cmp(&b.name));

        Ok(Self {
            instructions,
            skills,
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

    /// Reads the full `SKILL.md` contents for a discovered skill by exact name.
    pub fn load_skill_body(&self, name: &str) -> Result<Option<String>, CoreError> {
        let Some(meta) = self.skills.iter().find(|s| s.name == name) else {
            return Ok(None);
        };
        read_optional_utf8(&meta.path)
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
