//! Newly-introduced diagnostic tracking and report rendering.

use crate::lsp::{LspReport, LspStatus, Problem, Severity};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const MAX_RENDERED_PROBLEMS: usize = 20;
const MAX_RENDERED_BYTES: usize = 4_000;
const MAX_MESSAGE_LINES: usize = 3;
const MAX_MESSAGE_CHARS: usize = 300;

type ProblemKey = (Severity, Option<String>, String);

#[derive(Default)]
struct FileProblems {
    known: HashMap<ProblemKey, usize>,
    /// Problems the server published.
    published: Vec<Problem>,
    /// Problems in the last answer to a request, and the edit it was given for.
    answered: Vec<Problem>,
    answered_at_edit: u64,
    /// Counts of the problems in the last answer, also after a later edit.
    last_answer: HashMap<ProblemKey, usize>,
    /// Both together.
    current: Vec<Problem>,
    has_baseline: bool,
}

impl FileProblems {
    fn merge(&mut self, before_first_edit: bool) {
        let mut published = count_keys(&self.published);
        self.current = self.published.clone();
        self.current.extend(
            self.answered
                .iter()
                .filter(|problem| !take_one(&mut published, problem))
                .cloned(),
        );
        if before_first_edit {
            self.known = count_keys(&self.current);
            self.has_baseline = true;
        }
    }
}

/// Removes one `problem` from `counts`. Returns `false` if there is none.
fn take_one(counts: &mut HashMap<ProblemKey, usize>, problem: &Problem) -> bool {
    match counts.get_mut(&problem_key(problem)) {
        Some(count) if *count > 0 => {
            *count -= 1;
            true
        }
        _ => false,
    }
}

/// Tracks known vs current diagnostics across workspace files so only newly
/// introduced problems are reported after an edit.
#[derive(Default)]
pub(crate) struct ProblemTracker {
    files: HashMap<String, FileProblems>,
}

impl ProblemTracker {
    /// Records a diagnostic publication for `path` that arrived after `edit` edits.
    /// An answer for the same edit is kept, because servers publish in stages.
    pub(crate) fn publish(
        &mut self,
        path: PathBuf,
        problems: Vec<Problem>,
        edit: u64,
        before_first_edit: bool,
    ) {
        let entry = self.files.entry(path_key(&path)).or_default();
        entry.published = problems;
        if entry.answered_at_edit != edit {
            entry.answered.clear();
        }
        entry.merge(before_first_edit);
    }

    /// Records the answer to a request for the problems of `path` at `edit`, which
    /// replaces the previous answer. Published problems that no answer contained,
    /// such as those of a project check, are kept.
    pub(crate) fn answer(
        &mut self,
        path: &Path,
        problems: Vec<Problem>,
        edit: u64,
        before_first_edit: bool,
    ) {
        let entry = self.files.entry(path_key(path)).or_default();
        let mut previous = std::mem::replace(&mut entry.last_answer, count_keys(&problems));
        let published = std::mem::take(&mut entry.published);
        entry.published = published
            .into_iter()
            .filter(|problem| !take_one(&mut previous, problem))
            .collect();
        entry.answered = problems;
        entry.answered_at_edit = edit;
        entry.merge(before_first_edit);
    }

    /// Forgets a file that no longer exists or may no longer be read.
    pub(crate) fn forget(&mut self, path: &Path) {
        self.files.remove(&path_key(path));
    }

    /// Returns `true` if `path` has problems that no report has contained yet.
    pub(crate) fn has_unreported(&self, path: &Path) -> bool {
        self.files.get(&path_key(path)).is_some_and(|entry| {
            count_keys(&entry.current)
                .iter()
                .any(|(key, count)| entry.known.get(key).is_none_or(|known| known < count))
        })
    }

    /// Returns `true` if `path` has an earlier state to compare with: results
    /// from before its first edit, or a confirmed check.
    pub(crate) fn has_baseline(&self, path: &Path) -> bool {
        self.files
            .get(&path_key(path))
            .is_some_and(|entry| entry.has_baseline)
    }

    /// Returns `true` if every file in `problems` has an earlier state.
    pub(crate) fn have_baseline(&self, problems: &[Problem]) -> bool {
        problems
            .iter()
            .all(|problem| self.has_baseline(&problem.path))
    }

    /// Returns problems in `current` that are not in `known`, filtered by `min`
    /// severity (`Error` only, or `Error` and `Warning`).
    ///
    /// When `confirmed` is `true`, `known` is intersected with `current` first so
    /// fixed problems are forgotten and will be reported again if reintroduced.
    /// Returned problems are added to `known` so they are not reported twice.
    pub(crate) fn take_new(
        &mut self,
        edited: Option<&Path>,
        min: Severity,
        confirmed: bool,
    ) -> Vec<Problem> {
        let edited_key = edited.map(path_key);
        if let Some(key) = edited_key.as_ref().filter(|_| confirmed) {
            self.files.entry(key.clone()).or_default().has_baseline = true;
        }
        let mut results: Vec<(bool, Problem)> = Vec::new();

        for (file_key, entry) in &mut self.files {
            let is_edited = edited_key.as_deref() == Some(file_key.as_str());
            let mut known_remaining = entry.known.clone();
            let mut added_to_known: HashMap<ProblemKey, usize> = HashMap::new();

            for problem in &entry.current {
                let key = problem_key(problem);
                if let Some(count) = known_remaining.get_mut(&key)
                    && *count > 0
                {
                    *count -= 1;
                    continue;
                }
                if problem.severity <= min {
                    results.push((is_edited, problem.clone()));
                    *added_to_known.entry(key).or_insert(0) += 1;
                }
            }

            if confirmed {
                let current_counts = count_keys(&entry.current);
                entry.known.retain(|k, count| {
                    let cur = current_counts.get(k).copied().unwrap_or(0);
                    *count = (*count).min(cur);
                    *count > 0
                });
            }

            for (key, added) in added_to_known {
                *entry.known.entry(key).or_insert(0) += added;
            }
        }

        results.sort_by(|(a_edited, a), (b_edited, b)| {
            a.severity
                .cmp(&b.severity)
                .then_with(|| b_edited.cmp(a_edited))
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.line.cmp(&b.line))
                .then_with(|| a.column.cmp(&b.column))
        });

        results.into_iter().map(|(_, p)| p).collect()
    }
}

fn problem_key(problem: &Problem) -> ProblemKey {
    (
        problem.severity,
        problem.code.clone(),
        problem.message.clone(),
    )
}

fn count_keys(problems: &[Problem]) -> HashMap<ProblemKey, usize> {
    let mut counts = HashMap::new();
    for p in problems {
        *counts.entry(problem_key(p)).or_insert(0) += 1;
    }
    counts
}

/// Strips Windows verbatim prefixes (`\\?\` and `\\?\UNC\`).
pub(crate) fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// Normalized comparison key for paths (case-insensitive on Windows, `/` separators).
pub(crate) fn path_key(path: &Path) -> String {
    let stripped = strip_verbatim_prefix(path);
    let posix = stripped.to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    {
        posix.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        posix
    }
}

fn relative_display_path(workspace_root: &Path, path: &Path) -> String {
    let clean_root = strip_verbatim_prefix(workspace_root);
    let clean_path = strip_verbatim_prefix(path);

    let root_posix = clean_root
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    let path_posix = clean_path.to_string_lossy().replace('\\', "/");

    #[cfg(windows)]
    {
        let root_lower = root_posix.to_ascii_lowercase();
        let path_lower = path_posix.to_ascii_lowercase();
        if let Some(rest) = path_lower.strip_prefix(&root_lower)
            && (rest.is_empty() || rest.starts_with('/'))
        {
            let slice = &path_posix[root_posix.len()..];
            return slice.trim_start_matches('/').to_string();
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(rest) = path_posix.strip_prefix(&root_posix)
            && (rest.is_empty() || rest.starts_with('/'))
        {
            return rest.trim_start_matches('/').to_string();
        }
    }

    path_posix
}

fn truncate_message(message: &str) -> String {
    let mut lines = Vec::new();
    for line in message.lines().take(MAX_MESSAGE_LINES) {
        let cleaned: String = line
            .chars()
            .filter(|c| !c.is_control() || *c == '\t')
            .collect();
        lines.push(cleaned);
    }
    let joined = lines.join("\n");
    if joined.chars().count() <= MAX_MESSAGE_CHARS {
        return joined;
    }
    let mut out = String::new();
    for ch in joined.chars().take(MAX_MESSAGE_CHARS.saturating_sub(1)) {
        out.push(ch);
    }
    out.push('…');
    out
}

pub(crate) fn render_report(report: &LspReport, workspace_root: &Path) -> String {
    if report.new.is_empty() {
        return match &report.status {
            LspStatus::Confirmed => format!("[diagnostics] {}: no new problems", report.server),
            LspStatus::NoResultYet => format!("[diagnostics] {}: no result yet", report.server),
            LspStatus::Unavailable(reason) => format!("[diagnostics] {}: {reason}", report.server),
        };
    }

    let mut ordered: Vec<&Problem> = report.new.iter().collect();
    ordered.sort_by_key(|p| p.severity);

    let errors = ordered
        .iter()
        .filter(|p| p.severity == Severity::Error)
        .count();
    let warnings = ordered.len() - errors;

    let mut parts = Vec::new();
    if errors > 0 {
        parts.push(format!(
            "{errors} new {}",
            if errors == 1 { "error" } else { "errors" }
        ));
    }
    if warnings > 0 {
        parts.push(format!(
            "{warnings} new {}",
            if warnings == 1 { "warning" } else { "warnings" }
        ));
    }
    let summary = parts.join(", ");
    let baseline_note = if report.compared {
        ""
    } else {
        " (no earlier state to compare with)"
    };
    let mut out = format!("[diagnostics] {}: {summary}{baseline_note}", report.server);

    let trailing = match &report.status {
        LspStatus::NoResultYet => Some("\nno result yet for this edit".to_string()),
        LspStatus::Unavailable(reason) => Some(format!("\n{reason}")),
        LspStatus::Confirmed => None,
    };
    let trailing_len = trailing.as_ref().map_or(0, String::len);

    let total = ordered.len();
    let mut shown = 0usize;

    for problem in ordered.iter().take(MAX_RENDERED_PROBLEMS) {
        let rel = relative_display_path(workspace_root, &problem.path);
        let sev = match problem.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        let code_part = match &problem.code {
            Some(c) if !c.is_empty() => format!("[{c}]"),
            _ => String::new(),
        };
        let msg = truncate_message(&problem.message);
        let entry = format!(
            "\n{rel}:{}:{} {sev}{code_part}: {msg}",
            problem.line, problem.column
        );

        let remaining_after = total.saturating_sub(shown + 1);
        let footer_reserve = if remaining_after > 0 {
            format!("\n... {remaining_after} more not shown").len()
        } else {
            0
        };

        if out.len() + entry.len() + footer_reserve + trailing_len > MAX_RENDERED_BYTES {
            break;
        }
        out.push_str(&entry);
        shown += 1;
    }

    let omitted = total.saturating_sub(shown);
    if omitted > 0 {
        out.push_str(&format!("\n... {omitted} more not shown"));
    }
    if let Some(t) = trailing
        && out.len() + t.len() <= MAX_RENDERED_BYTES
    {
        out.push_str(&t);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::ProblemTracker;
    use crate::lsp::{LspReport, LspStatus, Problem, Severity};
    use std::path::{Path, PathBuf};

    fn prob(path: &str, line: u32, severity: Severity, code: Option<&str>, msg: &str) -> Problem {
        Problem {
            path: PathBuf::from(path),
            line,
            column: 1,
            severity,
            code: code.map(str::to_string),
            message: msg.to_string(),
        }
    }

    #[test]
    fn line_shift_is_not_a_new_problem() {
        let mut tracker = ProblemTracker::default();
        let file = PathBuf::from("/ws/src/lib.rs");
        tracker.publish(
            file.clone(),
            vec![prob(
                "/ws/src/lib.rs",
                10,
                Severity::Error,
                Some("E0308"),
                "mismatched",
            )],
            0,
            true,
        );
        tracker.publish(
            file.clone(),
            vec![prob(
                "/ws/src/lib.rs",
                15,
                Severity::Error,
                Some("E0308"),
                "mismatched",
            )],
            0,
            false,
        );
        let new = tracker.take_new(Some(&file), Severity::Warning, true);
        assert!(new.is_empty(), "line shift must not be new: {new:?}");
    }

    #[test]
    fn a_confirmed_check_is_an_earlier_state() {
        let mut tracker = ProblemTracker::default();
        let file = Path::new("/ws/src/lib.rs");
        tracker.take_new(Some(file), Severity::Warning, false);
        assert!(!tracker.has_baseline(file));
        tracker.take_new(Some(file), Severity::Warning, true);
        assert!(tracker.has_baseline(file));
    }

    #[test]
    fn second_identical_problem_is_new() {
        let mut tracker = ProblemTracker::default();
        let file = PathBuf::from("/ws/src/lib.rs");
        let p1 = prob(
            "/ws/src/lib.rs",
            10,
            Severity::Error,
            Some("E0308"),
            "mismatched",
        );
        let p2 = prob(
            "/ws/src/lib.rs",
            20,
            Severity::Error,
            Some("E0308"),
            "mismatched",
        );
        tracker.publish(file.clone(), vec![p1.clone()], 0, true);
        tracker.publish(file.clone(), vec![p1, p2], 0, false);
        let new = tracker.take_new(Some(&file), Severity::Warning, true);
        assert_eq!(new.len(), 1);
        assert_eq!(new[0].line, 20);
    }

    #[test]
    fn late_problem_is_reported_by_the_next_take() {
        let mut tracker = ProblemTracker::default();
        let file = PathBuf::from("/ws/src/lib.rs");
        tracker.publish(file.clone(), vec![], 0, true);
        // First take happens before the late publish arrives (unconfirmed).
        let first = tracker.take_new(Some(&file), Severity::Warning, false);
        assert!(first.is_empty());

        // Late publish arrives.
        tracker.publish(
            file.clone(),
            vec![prob(
                "/ws/src/lib.rs",
                5,
                Severity::Error,
                Some("E0308"),
                "late",
            )],
            0,
            false,
        );
        let second = tracker.take_new(Some(&file), Severity::Warning, true);
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].message, "late");
    }

    #[test]
    fn old_problem_missing_from_an_early_stage_is_not_new() {
        let mut tracker = ProblemTracker::default();
        let file = PathBuf::from("/ws/src/lib.rs");
        let old = prob("/ws/src/lib.rs", 3, Severity::Error, Some("E0308"), "old");
        tracker.publish(file.clone(), vec![old.clone()], 0, true);

        // Early stage temporarily omits `old`, and check times out (confirmed = false).
        tracker.publish(file.clone(), vec![], 0, false);
        let first = tracker.take_new(Some(&file), Severity::Warning, false);
        assert!(first.is_empty());

        // Next stage brings `old` back.
        tracker.publish(file.clone(), vec![old], 0, false);
        let second = tracker.take_new(Some(&file), Severity::Warning, true);
        assert!(
            second.is_empty(),
            "old problem must not be reported as new: {second:?}"
        );
    }

    #[test]
    fn fixed_problem_that_returns_is_new() {
        let mut tracker = ProblemTracker::default();
        let file = PathBuf::from("/ws/src/lib.rs");
        let p = prob("/ws/src/lib.rs", 3, Severity::Error, Some("E0308"), "boom");
        tracker.publish(file.clone(), vec![p.clone()], 0, true);

        // Fixed and confirmed.
        tracker.publish(file.clone(), vec![], 0, false);
        let first = tracker.take_new(Some(&file), Severity::Warning, true);
        assert!(first.is_empty());

        // Re-introduced.
        tracker.publish(file.clone(), vec![p], 0, false);
        let second = tracker.take_new(Some(&file), Severity::Warning, true);
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].message, "boom");
    }

    #[test]
    fn render_lists_errors_first_and_is_bounded() {
        let mut problems = Vec::new();
        for i in 0..15 {
            problems.push(prob(
                "/ws/src/lib.rs",
                i + 1,
                Severity::Warning,
                Some("W1"),
                &format!("warn {i}"),
            ));
        }
        for i in 0..15 {
            problems.push(prob(
                "/ws/src/lib.rs",
                i + 100,
                Severity::Error,
                Some("E1"),
                &format!("err {i}"),
            ));
        }

        let report = LspReport {
            server: "rust".to_string(),
            status: LspStatus::Confirmed,
            new: problems,
            compared: true,
        };
        let rendered = report.render(Path::new("/ws"));
        assert!(
            rendered.len() <= 4_000,
            "rendered length {} > 4000",
            rendered.len()
        );
        assert!(rendered.contains("10 more not shown"), "{rendered}");

        let problem_lines: Vec<&str> = rendered
            .lines()
            .filter(|l| l.starts_with("src/lib.rs:"))
            .collect();
        assert_eq!(problem_lines.len(), 20, "{rendered}");
        // First 15 problem lines must be errors, next 5 warnings.
        for line in &problem_lines[..15] {
            assert!(line.contains("error[E1]:"), "expected error first: {line}");
        }
        for line in &problem_lines[15..] {
            assert!(
                line.contains("warning[W1]:"),
                "expected warning after errors: {line}"
            );
        }
    }
}
