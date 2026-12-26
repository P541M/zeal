//! Hierarchical project instruction discovery (`AGENTS.md`, `CLAUDE.md`,
//! `.zeal/rules/*.md`) and `SKILL.md` progressive-disclosure loader.

use crate::CoreError;
use crate::acl::replace_owner_only_file;
use crate::permissions::strip_windows_verbatim_prefix;
use crate::store::EventStore;
use crate::trust::{is_link, workspace_key};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use zeal_protocol::{ExtensionScope, SkillInfo, SkillState};
use zeal_tools::sha256_hex;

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
    pub disabled: &'a DisabledSkills,
}

/// Skills that the user turned off, by scope and lower-case name.
///
/// Skills of the user and of plugins are off in every workspace, and those of a project in
/// that workspace only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DisabledSkills(HashSet<(String, String)>);

impl DisabledSkills {
    /// Loads what applies to the workspace of a session, whose `workspace_root` is the main
    /// folder even if a turn works in a worktree of it.
    pub fn load(store: &EventStore, workspace_root: &str) -> Result<Self, CoreError> {
        let key = workspace_key(Path::new(workspace_root)).ok();
        store
            .disabled_skills_for_workspace(key.as_deref())
            .map(Self)
    }

    fn contains(&self, scope: ExtensionScope, name: &str) -> bool {
        // The user and plugins share one list of names, and so one switch for each name.
        let scopes: &[&str] = match scope {
            ExtensionScope::Project => &["project"],
            ExtensionScope::Global | ExtensionScope::Plugin => &["global", "plugin"],
        };
        scopes
            .iter()
            .any(|scope| self.0.contains(&((*scope).to_string(), skill_id(name))))
    }
}

/// The key of a skill in the list of disabled ones. Names that differ only in case are the
/// same skill, as they are when skills are discovered.
fn skill_id(name: &str) -> String {
    name.to_lowercase()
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
            disabled: &DisabledSkills::default(),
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

        let mut skills = Vec::new();
        let mut skill_bodies = HashMap::new();
        for found in scan_skills(sources) {
            if let (SkillState::Active, Some(body)) = (found.info.state, found.body) {
                skill_bodies.insert(found.info.name.clone(), body);
                skills.push(SkillMeta {
                    name: found.info.name,
                    description: found.info.description,
                    path: found.path,
                    scope: found.source,
                });
            }
        }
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
/// shadowed, untrusted, disabled, or invalid (spec §4).
#[must_use]
pub fn list_skills(sources: &SkillSources<'_>) -> Vec<SkillInfo> {
    scan_skills(sources)
        .into_iter()
        .map(|found| found.info)
        .collect()
}

/// The skill that `name` stands for in `sources`, with its `SKILL.md` text. It can be
/// disabled. The error tells why there is none.
pub(crate) fn find_skill(
    sources: &SkillSources<'_>,
    name: &str,
) -> Result<(SkillInfo, String), String> {
    let id = skill_id(name);
    let mut reason = format!("there is no skill '{name}' here");
    for found in scan_skills(sources) {
        if skill_id(&found.info.name) != id {
            continue;
        }
        match (found.info.state, found.body) {
            (SkillState::Active | SkillState::Disabled, Some(body)) => {
                return Ok((found.info, body));
            }
            (SkillState::Untrusted, _) => {
                reason = format!("the skill '{name}' needs a trusted workspace");
            }
            (SkillState::Invalid, _) => {
                reason = format!("the skill '{name}' is invalid");
            }
            _ => {}
        }
    }
    Err(reason)
}

/// Turns the skill that `name` stands for in `sources` on or off.
pub(crate) fn toggle_skill(
    store: &EventStore,
    sources: &SkillSources<'_>,
    name: &str,
    enabled: bool,
) -> Result<Result<(), String>, CoreError> {
    let info = match find_skill(sources, name) {
        Ok((info, _)) => info,
        Err(reason) => return Ok(Err(reason)),
    };
    let (scope, workspace) = match info.scope {
        ExtensionScope::Global => ("global", None),
        ExtensionScope::Plugin => ("plugin", None),
        ExtensionScope::Project => ("project", Some(workspace_key(sources.workspace_root)?)),
    };
    store.set_skill_enabled(
        &skill_id(&info.name),
        scope,
        workspace.as_deref(),
        &info.path,
        enabled,
    )?;
    Ok(Ok(()))
}

/// Saves `content` as the user's skill `name` and returns its file.
///
/// With `expected` it replaces the skill whose text has that hash, wherever that is in the
/// skills folder. Without it the skill is a new one in `<config_dir>/skills/<name>/SKILL.md`.
/// Nothing is written unless the skill is valid, and never through a link.
pub(crate) fn save_global_skill(
    config_dir: &Path,
    name: &str,
    content: &str,
    expected: Option<&str>,
) -> Result<PathBuf, String> {
    validate_skill(name, content)?;
    let write_error = |err: std::io::Error| format!("could not save the skill: {err}");
    let mut same_name = scan_skills(&SkillSources {
        workspace_root: Path::new(""),
        config_dir,
        plugin_dirs: &[],
        project_allowed: false,
        disabled: &DisabledSkills::default(),
    })
    .into_iter()
    .filter(|found| skill_id(&found.info.name) == skill_id(name));
    let current = match expected {
        None => same_name.next(),
        Some(_) => same_name.find(|found| found.body.is_some()),
    };
    let new_file = config_dir.join("skills").join(name).join("SKILL.md");
    let file = match (expected, current) {
        (None, None) if fs::symlink_metadata(&new_file).is_ok() => {
            return Err(format!("'{}' holds another skill", new_file.display()));
        }
        (None, None) => new_file,
        (None, Some(_)) => return Err(format!("there already is a skill named '{name}'")),
        (Some(expected), Some(found))
            if found.body.as_deref().is_some_and(|body| {
                sha256_hex(body.as_bytes()).eq_ignore_ascii_case(expected.trim())
            }) =>
        {
            found.path
        }
        (Some(_), _) => {
            return Err(format!(
                "the skill '{name}' has changed in the meantime; open it again"
            ));
        }
    };

    fs::create_dir_all(config_dir).map_err(write_error)?;
    let dir = file.parent().unwrap_or(config_dir);
    for dir in [config_dir.join("skills").as_path(), dir] {
        match fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() && !is_link(&meta) => {}
            Ok(_) => return Err(format!("'{}' is not a regular folder", dir.display())),
            Err(err) if err.kind() == ErrorKind::NotFound => {
                fs::create_dir(dir).map_err(write_error)?;
            }
            Err(err) => return Err(write_error(err)),
        }
    }
    if fs::symlink_metadata(&file).is_ok_and(|meta| is_link(&meta) || !meta.is_file()) {
        return Err(format!("'{}' is not a regular file", file.display()));
    }
    replace_owner_only_file(&file, content.as_bytes())
        .map_err(|err| format!("could not save the skill: {err}"))?;
    Ok(file)
}

fn validate_skill(name: &str, content: &str) -> Result<(), String> {
    let is_plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_';
    if name.is_empty() || name.len() > MAX_SKILL_NAME_CHARS || !name.chars().all(is_plain) {
        return Err(format!(
            "a skill name must be 1 to {MAX_SKILL_NAME_CHARS} characters from a-z, 0-9, '-', and '_'"
        ));
    }
    if is_windows_device(name) {
        return Err("this skill name is reserved on Windows".to_string());
    }
    if content.len() as u64 > MAX_SKILL_BYTES {
        return Err(format!("skill file exceeds {} KiB", MAX_SKILL_BYTES / 1024));
    }
    let (found, description) = parse_skill_frontmatter(content)
        .ok_or("the skill must start with frontmatter that has a name and a description")?;
    if found != name {
        return Err(format!("the name in the frontmatter must be '{name}'"));
    }
    single_line_description(&description).map(drop)
}

/// Device names that Windows gives to a file of that name in any folder.
fn is_windows_device(name: &str) -> bool {
    matches!(name, "con" | "prn" | "aux" | "nul")
        || ["com", "lpt"].iter().any(|device| {
            name.strip_prefix(device)
                .is_some_and(|port| port.len() == 1 && port.bytes().all(|b| b.is_ascii_digit()))
        })
}

fn single_line_description(raw: &str) -> Result<String, String> {
    let description = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if description.is_empty()
        || description.chars().count() > MAX_SKILL_DESC_CHARS
        || description.chars().any(char::is_control)
    {
        return Err(format!(
            "skill description must be 1 to {MAX_SKILL_DESC_CHARS} single-line characters"
        ));
    }
    Ok(description)
}

/// A `SKILL.md` and what became of it.
struct FoundSkill {
    info: SkillInfo,
    path: PathBuf,
    /// `global`, `plugin:<id>`, or `project:<folder>`.
    source: String,
    /// Text of a skill that is active or only disabled.
    body: Option<String>,
}

fn scan_skills(sources: &SkillSources<'_>) -> Vec<FoundSkill> {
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
    // An empty root stands for no workspace, not for the current directory.
    if !sources.workspace_root.as_os_str().is_empty() {
        for folder in [".zeal", ".agents", ".claude"] {
            skill_roots.push((
                sources.workspace_root.join(folder).join("skills"),
                ExtensionScope::Project,
                format!("project:{folder}"),
            ));
        }
    }

    let mut seen_names = HashSet::new();
    let mut all = Vec::new();

    for (dir, scope, source) in skill_roots {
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

            let mut found = FoundSkill {
                info: SkillInfo {
                    name: child
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("unknown")
                        .to_string(),
                    description: String::new(),
                    scope,
                    path: skill_file.display().to_string(),
                    bytes: fs::metadata(&skill_file).map(|m| m.len()).unwrap_or(0),
                    state: SkillState::Invalid,
                    detail: None,
                },
                path: skill_file,
                source: source.clone(),
                body: None,
            };
            if let Err(reason) = read_skill(&mut found, real_ws.as_deref()) {
                found.info.detail = Some(reason);
                all.push(found);
                continue;
            }

            let (state, detail) = if scope == ExtensionScope::Project && !sources.project_allowed {
                (SkillState::Untrusted, Some("workspace trust required"))
            } else if !seen_names.insert(skill_id(&found.info.name)) {
                (
                    SkillState::Shadowed,
                    Some("shadowed by higher-precedence skill"),
                )
            } else if sources.disabled.contains(scope, &found.info.name) {
                (SkillState::Disabled, Some("turned off"))
            } else {
                (SkillState::Active, None)
            };
            if !matches!(state, SkillState::Active | SkillState::Disabled) {
                found.body = None;
            }
            found.info.state = state;
            found.info.detail = detail.map(str::to_string);
            all.push(found);
        }
    }

    all
}

/// Fills in the name, description, and text of `found`. An error tells why it is invalid.
fn read_skill(found: &mut FoundSkill, real_ws: Option<&Path>) -> Result<(), String> {
    // Project skills must resolve inside the workspace before any bytes are read.
    if found.info.scope == ExtensionScope::Project {
        let inside = match (real_ws, fs::canonicalize(&found.path)) {
            (Some(ws), Ok(real_skill)) => {
                path_inside_workspace(&strip_windows_verbatim_prefix(real_skill), ws)
            }
            _ => false,
        };
        if !inside {
            return Err("skill resolves outside the workspace".to_string());
        }
    }
    let raw = read_bounded_skill_utf8(&found.path)?;
    let (name, description) = parse_skill_frontmatter(&raw)
        .ok_or("missing or malformed frontmatter (requires name and description)")?;
    if name.is_empty()
        || name.chars().count() > MAX_SKILL_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(format!(
            "skill name must be 1 to {MAX_SKILL_NAME_CHARS} printable characters"
        ));
    }
    found.info.name = name;
    found.info.description = single_line_description(&description)?;
    found.body = Some(raw);
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_values_are_read_without_their_escapes() {
        for (quoted, plain) in [
            (r#""say \"hi\" to C:\\x""#, r#"say "hi" to C:\x"#),
            (r#""a \n b""#, r#"a \n b"#),
            ("'it''s'", "it's"),
            ("plain \\ text", "plain \\ text"),
            ("\"", "\""),
        ] {
            assert_eq!(unquote_yaml(quoted), plain);
        }
    }
}
