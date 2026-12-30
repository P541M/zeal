//! End-of-turn summary recording, execution-evidence check classification,
//! validated GitHub PR extraction, and interrupted-turn crash reconciliation.

use crate::hooks::Hook;
use crate::permissions::{ToolActionKind, redact_secrets};
use crate::recovery::ToolEffects;
use crate::usage::TurnUsage;
use std::collections::{HashMap, HashSet};
use std::time::Instant;
use zeal_protocol::{
    CheckpointKind, EventEnvelope, HookStage, PullKey, ServerEvent, ToolCallStatus,
    TurnChangesSummary, TurnCheckEntry, TurnCheckKind, TurnCheckOutcome, TurnCheckSource,
    TurnOutcome, TurnPullRequestRef, TurnPullRequestSource, TurnSummary, TurnUsageSummary,
    sanitize_single_line_text,
};

const MAX_PROMPTED_COMMANDS: usize = 128;
const MAX_PR_OUTPUT_BYTES: usize = 8 * 1024;
const MAX_PULL_REQUESTS: usize = 8;
const MAX_LABEL_CHARS: usize = 120;
const MAX_PR_TITLE_CHARS: usize = 160;

/// Identifies a shell command across the permission query (which sees the full text)
/// and tool events (which may carry a truncated first-line summary).
pub(crate) fn command_key(command: &str) -> String {
    redact_secrets(command)
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(100)
        .collect()
}

const fn can_change_something(action: ToolActionKind) -> bool {
    !matches!(action, ToolActionKind::Read | ToolActionKind::Search)
}

struct InFlightToolRecord {
    tool_name: String,
    action: ToolActionKind,
    command: String,
    /// Matches this call to the permission decision, which can come after its start.
    key: String,
    capture_pr_output: bool,
    pr_output_tail: String,
}

/// Collects execution-only evidence during a single turn and produces a [`TurnSummary`].
///
/// This recorder never inspects assistant prose (`TokenDelta` / `ThinkingDelta`).
pub struct TurnRecorder {
    started_at: Instant,
    turn_seq: u64,
    had_any_tool_call: bool,
    mutating_tool_calls: u32,
    edit_epoch: u64,
    turn_checkpoint_id: Option<String>,
    pre_shell_checkpoint_ids: Vec<String>,
    checkpoint_failed: Option<String>,
    prompted_full_commands: HashMap<String, String>,
    denied_command_keys: HashSet<String>,
    in_flight_tools: HashMap<String, InFlightToolRecord>,
    checks: Vec<(u64, TurnCheckEntry)>,
    pull_requests: Vec<TurnPullRequestRef>,
    /// Finished calls of tools that can change something, except denied ones.
    side_effect_tools: Vec<String>,
    /// Provider-reported model IDs in order of first use (cap 8).
    models: Vec<String>,
    /// Most recently reported model ID in this turn.
    last_reported_model: Option<String>,
}

impl TurnRecorder {
    /// Creates a new recorder for the turn started by `turn_seq`.
    #[must_use]
    pub fn new(turn_seq: u64) -> Self {
        Self {
            started_at: Instant::now(),
            turn_seq,
            had_any_tool_call: false,
            mutating_tool_calls: 0,
            edit_epoch: 0,
            turn_checkpoint_id: None,
            pre_shell_checkpoint_ids: Vec::new(),
            checkpoint_failed: None,
            prompted_full_commands: HashMap::new(),
            denied_command_keys: HashSet::new(),
            in_flight_tools: HashMap::new(),
            checks: Vec::new(),
            pull_requests: Vec::new(),
            side_effect_tools: Vec::new(),
            models: Vec::new(),
            last_reported_model: None,
        }
    }

    /// Records a sanitized provider-reported model ID for this turn.
    ///
    /// Returns `true` if `model` differs from the previously reported model in this turn.
    /// Unique model IDs are retained in order of first use (up to 8).
    pub fn record_model(&mut self, model: &str) -> bool {
        if self.last_reported_model.as_deref() == Some(model) {
            return false;
        }
        self.last_reported_model = Some(model.to_string());
        if self.models.len() < 8 && !self.models.iter().any(|m| m == model) {
            self.models.push(model.to_string());
        }
        true
    }

    /// Returns the most recently reported model ID for this turn, if any.
    #[must_use]
    pub fn last_reported_model(&self) -> Option<String> {
        self.last_reported_model.clone()
    }

    /// Returns `true` if any tool call started during this turn.
    #[must_use]
    pub const fn had_any_tool_call(&self) -> bool {
        self.had_any_tool_call
    }

    /// Returns the count of non-read/non-search tool calls attempted during this turn.
    #[must_use]
    pub const fn mutating_tool_calls(&self) -> u32 {
        self.mutating_tool_calls
    }

    /// Records the pre-turn checkpoint ID (`CheckpointKind::Turn`).
    pub fn record_turn_checkpoint(&mut self, checkpoint_id: String) {
        self.turn_checkpoint_id = Some(checkpoint_id);
    }

    /// Records why the pre-turn checkpoint could not be taken.
    pub fn record_turn_checkpoint_failed(&mut self, reason: String) {
        self.checkpoint_failed = Some(truncate_clean(&reason, 200));
    }

    /// Records a pre-shell checkpoint ID taken during this turn.
    pub fn record_pre_shell_checkpoint(&mut self, checkpoint_id: String) {
        if !self.pre_shell_checkpoint_ids.contains(&checkpoint_id) {
            self.pre_shell_checkpoint_ids.push(checkpoint_id);
        }
    }

    /// Records the full shell command and allow/deny outcome from the permission broker.
    pub fn record_permission_outcome(&mut self, command: &str, allowed: bool) {
        let key = command_key(command);
        if key.is_empty() {
            return;
        }
        if !allowed {
            self.denied_command_keys.insert(key);
            return;
        }
        self.denied_command_keys.remove(&key);
        if self.prompted_full_commands.len() < MAX_PROMPTED_COMMANDS {
            self.prompted_full_commands.insert(key, command.to_string());
        }
    }

    /// Records the start of a tool call.
    pub fn record_tool_started(
        &mut self,
        call_id: &str,
        tool_name: &str,
        input_summary: &str,
        detail: Option<&str>,
        action: ToolActionKind,
    ) {
        self.had_any_tool_call = true;
        if can_change_something(action) {
            self.mutating_tool_calls = self.mutating_tool_calls.saturating_add(1);
        }

        let key = command_key(input_summary);
        let command = if action == ToolActionKind::Shell {
            full_command(input_summary, detail)
        } else {
            input_summary.to_string()
        };

        let capture_pr_output = may_emit_pull_request(tool_name, action, &command);
        self.in_flight_tools.insert(
            call_id.to_string(),
            InFlightToolRecord {
                tool_name: tool_name.to_string(),
                action,
                command,
                key,
                capture_pr_output,
                pr_output_tail: String::new(),
            },
        );
    }

    /// What the tools of this turn did so far, for a turn that did not complete.
    pub(crate) fn tool_effects(&self) -> ToolEffects {
        let mut unfinished: Vec<&str> = self
            .in_flight_tools
            .values()
            .filter(|rec| can_change_something(rec.action) && !self.is_denied(rec))
            .map(|rec| rec.tool_name.as_str())
            .collect();
        unfinished.sort_unstable();
        ToolEffects::new(
            self.side_effect_tools.iter().map(String::as_str),
            unfinished,
        )
    }

    /// The command as the permission broker saw it, or as the tool event described it.
    fn resolved_command(&self, rec: &InFlightToolRecord) -> String {
        self.prompted_full_commands
            .get(&rec.key)
            .unwrap_or(&rec.command)
            .clone()
    }

    fn is_denied(&self, rec: &InFlightToolRecord) -> bool {
        rec.action == ToolActionKind::Shell && self.denied_command_keys.contains(&rec.key)
    }

    fn push_shell_checks(&mut self, command: &str, outcome: TurnCheckOutcome) {
        let epoch = self.edit_epoch;
        self.checks.extend(
            shell_check_entries(command, outcome)
                .into_iter()
                .map(|entry| (epoch, entry)),
        );
    }

    /// Buffers a bounded tail of streamed tool output for PR-capable tools only.
    pub fn record_tool_output(&mut self, call_id: &str, chunk: &str) {
        let Some(rec) = self.in_flight_tools.get_mut(call_id) else {
            return;
        };
        if !rec.capture_pr_output || chunk.is_empty() {
            return;
        }
        append_tail_bounded(&mut rec.pr_output_tail, chunk, MAX_PR_OUTPUT_BYTES);
    }

    /// Records the completion of a tool call using its authoritative [`ToolCallStatus`].
    pub fn record_tool_completed(
        &mut self,
        call_id: &str,
        status: ToolCallStatus,
        is_error: bool,
        summary: &str,
        final_output: Option<&str>,
    ) {
        let Some(mut rec) = self.in_flight_tools.remove(call_id) else {
            return;
        };

        // Never treat a denied tool call as an executed verification check or PR action.
        if status == ToolCallStatus::Denied || self.is_denied(&rec) {
            return;
        }
        if can_change_something(rec.action) {
            self.side_effect_tools.push(rec.tool_name.clone());
        }

        if rec.action == ToolActionKind::Shell
            && let Some(outcome) = shell_outcome(status, is_error)
        {
            let command = self.resolved_command(&rec);
            self.push_shell_checks(&command, outcome);
        }

        // Only completed, non-error tool calls may contribute PR references.
        if status == ToolCallStatus::Completed && !is_error && rec.capture_pr_output {
            if let Some(out) = final_output {
                // The final output repeats what was streamed.
                rec.pr_output_tail.clear();
                append_tail_bounded(&mut rec.pr_output_tail, out, MAX_PR_OUTPUT_BYTES);
            }
            if !summary.is_empty() {
                append_tail_bounded(&mut rec.pr_output_tail, "\n", MAX_PR_OUTPUT_BYTES);
                append_tail_bounded(&mut rec.pr_output_tail, summary, MAX_PR_OUTPUT_BYTES);
            }
            let source = if is_github_pr_create_tool(&rec.tool_name) {
                TurnPullRequestSource::Linked
            } else {
                TurnPullRequestSource::ObservedInToolOutput
            };
            let found = extract_validated_github_prs(&rec.pr_output_tail, source);
            for pr in found {
                push_unique_pr(&mut self.pull_requests, pr);
            }
        }
    }

    /// Marks that a file edit succeeded, advancing the edit epoch so earlier passing
    /// checks are flagged as stale unless re-run.
    pub fn record_edit_succeeded(&mut self) {
        self.edit_epoch = self.edit_epoch.saturating_add(1);
    }

    /// Records a completed `post_edit` or `on_stop` lifecycle hook.
    pub fn record_hook_completed(&mut self, hook: &Hook, ok: bool, cancelled: bool) {
        if !matches!(hook.stage, HookStage::PostEdit | HookStage::OnStop) {
            return;
        }
        let outcome = match (ok, cancelled) {
            (true, _) => TurnCheckOutcome::Passed,
            (false, true) => TurnCheckOutcome::Aborted,
            (false, false) => TurnCheckOutcome::Failed,
        };
        self.checks.push((
            self.edit_epoch,
            TurnCheckEntry {
                kind: classify_hook_check(hook),
                outcome,
                source: TurnCheckSource::Hook,
                label: hook_label(hook.stage, &hook.name),
                stale: false,
            },
        ));
    }

    /// Records errors that the language server reported at the end of the turn.
    ///
    /// There is no counterpart for success: a server that is missing, still loading or
    /// timed out looks the same as one that found nothing.
    pub fn record_lsp_errors(&mut self) {
        self.checks.push((self.edit_epoch, lsp_error_entry()));
    }

    /// Consumes the recorder and produces the final redacted [`TurnSummary`].
    #[must_use]
    pub fn finalize(
        mut self,
        outcome: TurnOutcome,
        reason: Option<String>,
        usage: &TurnUsage,
        usage_incomplete: bool,
        changes: TurnChangesSummary,
        extra_prs: Vec<TurnPullRequestRef>,
    ) -> TurnSummary {
        // Any remaining in-flight shell checks did not finish -> record as Aborted.
        let mut remaining: Vec<(String, InFlightToolRecord)> =
            self.in_flight_tools.drain().collect();
        remaining.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, rec) in remaining {
            if rec.action == ToolActionKind::Shell && !self.is_denied(&rec) {
                let command = self.resolved_command(&rec);
                self.push_shell_checks(&command, TurnCheckOutcome::Aborted);
            }
        }

        // Determine the latest passing epoch per category so earlier passing checks
        // are marked stale only if an edit happened afterwards without a fresher pass.
        let mut latest_pass_epoch: HashMap<TurnCheckKind, u64> = HashMap::new();
        for (epoch, entry) in &self.checks {
            if entry.outcome == TurnCheckOutcome::Passed {
                let slot = latest_pass_epoch.entry(entry.kind).or_insert(0);
                *slot = (*slot).max(*epoch);
            }
        }

        let final_edit_epoch = self.edit_epoch;
        let checks: Vec<TurnCheckEntry> = self
            .checks
            .into_iter()
            .map(|(epoch, mut entry)| {
                if entry.outcome == TurnCheckOutcome::Passed && epoch < final_edit_epoch {
                    let refreshed = latest_pass_epoch
                        .get(&entry.kind)
                        .is_some_and(|e| *e >= final_edit_epoch);
                    if !refreshed {
                        entry.stale = true;
                    }
                }
                entry
            })
            .collect();

        // Merge durable session PR links first so `Linked` wins over `ObservedInToolOutput`.
        let mut pull_requests = Vec::new();
        for pr in extra_prs {
            if pr.is_valid() {
                push_unique_pr(&mut pull_requests, pr);
            }
        }
        for pr in self.pull_requests {
            if pr.is_valid() {
                push_unique_pr(&mut pull_requests, pr);
            }
        }

        let usage_summary = TurnUsageSummary {
            input_tokens: usage.input_tokens,
            cached_tokens: usage.cached_tokens,
            output_tokens: usage.output_tokens,
            cost_micros: usage.cost_micros,
            incomplete: usage_incomplete,
        };

        let elapsed_ms = u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);

        TurnSummary {
            turn_seq: self.turn_seq,
            outcome,
            reason: reason
                .map(|r| truncate_clean(&r, 240))
                .filter(|r| !r.is_empty()),
            elapsed_ms: Some(elapsed_ms),
            usage: usage_summary,
            mutating_tool_calls: self.mutating_tool_calls,
            changes,
            checks,
            checkpoint_id: self.turn_checkpoint_id,
            pre_shell_checkpoint_ids: self.pre_shell_checkpoint_ids,
            checkpoint_failed: self.checkpoint_failed,
            pull_requests,
            models: self.models,
        }
    }
}

fn shell_outcome(status: ToolCallStatus, is_error: bool) -> Option<TurnCheckOutcome> {
    match status {
        ToolCallStatus::Completed if !is_error => Some(TurnCheckOutcome::Passed),
        ToolCallStatus::Completed | ToolCallStatus::Failed => Some(TurnCheckOutcome::Failed),
        ToolCallStatus::Cancelled => Some(TurnCheckOutcome::Aborted),
        ToolCallStatus::Running | ToolCallStatus::Denied => None,
    }
}

/// Returns the checks that a shell command ran, with what its exit reveals about each.
fn shell_check_entries(command: &str, outcome: TurnCheckOutcome) -> Vec<TurnCheckEntry> {
    let entry = |outcome| {
        move |(kind, label)| TurnCheckEntry {
            kind,
            outcome,
            source: TurnCheckSource::Shell,
            label,
            stale: false,
        }
    };
    if outcome != TurnCheckOutcome::Failed {
        return classify_command_checks(command, true)
            .into_iter()
            .map(entry(outcome))
            .collect();
    }
    let mut entries: Vec<TurnCheckEntry> = classify_command_checks(command, false)
        .into_iter()
        .map(entry(outcome))
        .collect();
    if entries.iter().any(|e| e.kind == TurnCheckKind::Other) {
        entries.extend(
            classify_command_checks(command, true)
                .into_iter()
                .map(entry(TurnCheckOutcome::Inconclusive)),
        );
    }
    entries
}

/// The turn that started and never ended: the sequence number of its prompt, and the events
/// since it started.
pub(crate) fn find_unfinished_turn(events: &[EventEnvelope]) -> Option<(u64, &[EventEnvelope])> {
    let is_user = |e: &&EventEnvelope| matches!(e.event, ServerEvent::UserMessage { .. });
    let open_from = events
        .iter()
        .rposition(|e| match &e.event {
            ServerEvent::TurnSummary { .. }
            | ServerEvent::TurnCompleted
            | ServerEvent::TurnCancelled => true,
            ServerEvent::AgentStateChanged { state } => state == "idle",
            _ => false,
        })
        .map_or(0, |idx| idx + 1);
    let (closed, open) = events.split_at(open_from);
    let started = open.iter().position(
        |e| matches!(&e.event, ServerEvent::AgentStateChanged { state } if state == "streaming"),
    )?;
    let tail = &open[started..];
    // Prompts run in order. One that arrived during an earlier turn is in `closed`, after
    // the prompt of that turn.
    let turn_seq = match open[..started].iter().find(is_user) {
        Some(prompt) => prompt.seq,
        None => {
            let last_run = closed.iter().rev().find_map(|e| match &e.event {
                ServerEvent::TurnSummary { summary } => Some(summary.turn_seq),
                ServerEvent::TurnInterrupted { turn_seq, .. } => Some(*turn_seq),
                _ => None,
            });
            closed
                .iter()
                .filter(is_user)
                .find(|e| last_run.is_some_and(|seq| e.seq > seq))
                .or_else(|| closed.iter().rev().find(is_user))?
                .seq
        }
    };
    Some((turn_seq, tail))
}

/// Rebuilds the command from a tool event. `detail` has the full text of commands that are
/// long or span lines, optionally after a `cwd:` line. `summary` is cut to one line.
fn full_command(summary: &str, detail: Option<&str>) -> String {
    let Some(detail) = detail.filter(|d| !d.trim().is_empty()) else {
        return summary.to_string();
    };
    match detail.split_once('\n') {
        Some((first, rest)) if first.starts_with("cwd: ") => rest.to_string(),
        _ => detail.to_string(),
    }
}

fn hook_label(stage: HookStage, name: &str) -> String {
    truncate_clean(&format!("{}: {name}", stage.as_str()), MAX_LABEL_CHARS)
}

fn lsp_error_entry() -> TurnCheckEntry {
    TurnCheckEntry {
        kind: TurnCheckKind::Lint,
        outcome: TurnCheckOutcome::Failed,
        source: TurnCheckSource::Lsp,
        label: "language-server diagnostics".to_string(),
        stale: false,
    }
}

/// Classifies executed shell commands into verification check categories (`Build`, `Lint`, `Test`).
///
/// Uses quote-aware tokenization and executable-prefix matching so prose-echoing commands
/// like `echo "cargo test passed"`, `rg "pytest"`, or `git commit -m "tests pass"` never match.
#[must_use]
pub fn classify_command_checks(command: &str, succeeded: bool) -> Vec<(TurnCheckKind, String)> {
    let trimmed = command.trim();
    // The hidden end of a truncated command could change what its exit means.
    if trimmed.is_empty() || trimmed.ends_with("...") || trimmed.ends_with('…') {
        return Vec::new();
    }

    let tokens = tokenize_shell(trimmed);
    if tokens.is_empty() {
        return Vec::new();
    }

    let (segments, operators) = split_shell_segments(&tokens);
    // A background command reports success before it finishes.
    if segments.is_empty() || operators.contains(&ShellOp::Background) {
        return Vec::new();
    }

    // Filter out harmless leading setup segments (e.g. `cd dir`, `Set-Location dir`,
    // PowerShell `$env:PATH = ...`) so `$env:PATH = "..."; cargo test` classifies cleanly.
    let mut start_idx = 0;
    while start_idx + 1 < segments.len()
        && matches!(operators.get(start_idx), Some(ShellOp::And | ShellOp::Semi))
        && is_setup_only_segment(&segments[start_idx])
    {
        start_idx += 1;
    }

    let active_segments = &segments[start_idx..];
    let active_ops = if start_idx < operators.len() {
        &operators[start_idx..]
    } else {
        &[]
    };

    if active_segments.len() == 1 {
        return classify_single_segment(&active_segments[0])
            .into_iter()
            .collect();
    }

    // If any operator is `||`, `;`, or `|` among multiple active segments, we cannot
    // honestly attribute individual segment pass/fail results.
    let all_and = active_ops.iter().all(|op| *op == ShellOp::And);
    if !all_and {
        return Vec::new();
    }

    // Pure `&&` chain:
    let matched: Vec<(TurnCheckKind, String)> = active_segments
        .iter()
        .filter_map(|seg| classify_single_segment(seg))
        .collect();
    if matched.is_empty() {
        return Vec::new();
    }

    if succeeded {
        matched
    } else {
        let first_kind = matched[0].0;
        let same_kind = matched.iter().all(|(k, _)| *k == first_kind);
        let compound_label = truncate_clean(trimmed, MAX_LABEL_CHARS);
        if same_kind {
            vec![(first_kind, compound_label)]
        } else {
            // Multiple distinct check kinds failed in an `&&` chain: do not guess which
            // one failed or falsely mark an earlier one as passed.
            vec![(TurnCheckKind::Other, compound_label)]
        }
    }
}

/// Classifies a lifecycle hook (`post_edit` / `on_stop`) into a [`TurnCheckKind`].
#[must_use]
pub fn classify_hook_check(hook: &Hook) -> TurnCheckKind {
    if !hook.command.is_empty() {
        let joined = hook.command.join(" ");
        let checks = classify_command_checks(&joined, true);
        if let Some((kind, _)) = checks.first() {
            return *kind;
        }
    }
    classify_hook_name(&hook.name)
}

/// Extracts validated canonical GitHub pull request references from executed tool output.
///
/// Supports both canonical `https://github.com/<owner>/<repo>/pull/<number>` URLs and
/// structured JSON tool outputs (`html_url`, or `{ number, base: { repo }, title, state }`).
#[must_use]
pub fn extract_validated_github_prs(
    text: &str,
    source: TurnPullRequestSource,
) -> Vec<TurnPullRequestRef> {
    let mut out = Vec::new();

    // 1. Try structured JSON first if the text looks like JSON.
    let trimmed = text.trim();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
            extract_prs_from_json(&val, source, &mut out);
        }
    }

    // 2. Scan for canonical `https://github.com/<owner>/<repo>/pull/<number>` URLs.
    let prefix = "https://github.com/";
    let mut search = text;
    while let Some(idx) = search.find(prefix) {
        let after = &search[idx + prefix.len()..];
        let token_len = after
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(
                        c,
                        '"' | '\'' | '<' | '>' | ')' | ']' | '}' | ',' | ';' | '`'
                    )
            })
            .unwrap_or(after.len());
        // A URL at the end of a sentence keeps its punctuation.
        let candidate = after[..token_len].trim_end_matches(['.', ':', '!']);
        if let Some(pr) = parse_canonical_pr_path(candidate, None, None, source) {
            push_unique_pr(&mut out, pr);
        }
        search = &after[token_len..];
    }

    out
}

/// Reconciles an unclosed turn from persisted session events after an unexpected crash or kill.
///
/// Returns `Some(TurnSummary)` only when a turn started streaming after the last turn
/// ended. Prompts that were still queued never ran, so they have no summary.
#[must_use]
pub fn reconcile_interrupted_summary(events: &[EventEnvelope]) -> Option<TurnSummary> {
    let (turn_seq, tail) = find_unfinished_turn(events)?;
    let mut usage = TurnUsage::default();
    let mut mutating_tool_calls: u32 = 0;
    let mut checkpoint_id: Option<String> = None;
    let mut pre_shell_checkpoint_ids: Vec<String> = Vec::new();
    let mut checkpoint_failed: Option<String> = None;
    // Shell commands that started and did not finish.
    let mut in_flight: HashMap<String, String> = HashMap::new();
    let mut checks: Vec<TurnCheckEntry> = Vec::new();
    let mut models: Vec<String> = Vec::new();

    for env in tail {
        match &env.event {
            ServerEvent::ModelReported { report } => {
                let model = report.model.trim();
                if !model.is_empty() && models.len() < 8 && !models.iter().any(|m| m == model) {
                    models.push(model.to_string());
                }
            }
            ServerEvent::UsageUpdated {
                input_tokens,
                cached_tokens,
                output_tokens,
                cost_micros,
                ..
            } => {
                usage.add(*input_tokens, *cached_tokens, *output_tokens, *cost_micros);
            }
            ServerEvent::CheckpointCreated { checkpoint } => match checkpoint.kind {
                CheckpointKind::Turn => {
                    checkpoint_id = Some(checkpoint.checkpoint_id.clone());
                }
                CheckpointKind::PreShell => {
                    if !pre_shell_checkpoint_ids.contains(&checkpoint.checkpoint_id) {
                        pre_shell_checkpoint_ids.push(checkpoint.checkpoint_id.clone());
                    }
                }
                CheckpointKind::Safety => {}
            },
            ServerEvent::CheckpointFailed {
                kind: CheckpointKind::Turn,
                reason,
            } => {
                checkpoint_failed = Some(truncate_clean(reason, 200));
            }
            ServerEvent::ToolCallStarted {
                call_id,
                tool_name,
                input_summary,
                detail,
                ..
            } => {
                if !is_readonly_tool_name(tool_name) {
                    mutating_tool_calls = mutating_tool_calls.saturating_add(1);
                }
                if is_shell_tool_name(tool_name) {
                    in_flight.insert(
                        call_id.clone(),
                        full_command(input_summary, detail.as_deref()),
                    );
                }
            }
            ServerEvent::ToolCallCompleted {
                call_id,
                is_error,
                status,
                ..
            } => {
                let status = status.unwrap_or(ToolCallStatus::Completed);
                if let Some(command) = in_flight.remove(call_id)
                    && let Some(outcome) = shell_outcome(status, *is_error)
                {
                    checks.extend(shell_check_entries(&command, outcome));
                }
            }
            ServerEvent::HookCompleted {
                stage, hook, ok, ..
            } if matches!(stage, HookStage::PostEdit | HookStage::OnStop) => {
                checks.push(TurnCheckEntry {
                    kind: classify_hook_name(hook),
                    outcome: if *ok {
                        TurnCheckOutcome::Passed
                    } else {
                        TurnCheckOutcome::Failed
                    },
                    source: TurnCheckSource::Hook,
                    label: hook_label(*stage, hook),
                    stale: false,
                });
            }
            ServerEvent::VerificationFailed { hook, .. } if hook == "language-server" => {
                checks.push(lsp_error_entry());
            }
            _ => {}
        }
    }

    // The interruption aborted the checks that were still running.
    let mut remaining: Vec<(String, String)> = in_flight.into_iter().collect();
    remaining.sort();
    for (_, command) in remaining {
        checks.extend(shell_check_entries(&command, TurnCheckOutcome::Aborted));
    }

    let changes = if mutating_tool_calls > 0 {
        TurnChangesSummary::unavailable(
            "Changes could not be measured after unexpected interruption",
        )
    } else {
        TurnChangesSummary::empty_turn_delta()
    };

    Some(TurnSummary {
        turn_seq,
        outcome: TurnOutcome::Interrupted,
        reason: Some("Turn was interrupted before completion".to_string()),
        elapsed_ms: None,
        usage: TurnUsageSummary {
            input_tokens: usage.input_tokens,
            cached_tokens: usage.cached_tokens,
            output_tokens: usage.output_tokens,
            cost_micros: usage.cost_micros,
            incomplete: true,
        },
        mutating_tool_calls,
        changes,
        checks,
        checkpoint_id,
        pre_shell_checkpoint_ids,
        checkpoint_failed,
        pull_requests: Vec::new(),
        models,
    })
}

// ---------------------------------------------------------------------------
// Shell tokenization & command classification helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum ShellToken {
    Word(String),
    Op(ShellOp),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellOp {
    And,
    Or,
    Semi,
    Pipe,
    Background,
}

fn tokenize_shell(input: &str) -> Vec<ShellToken> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut chars = input.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;

    while let Some(ch) = chars.next() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            continue;
        }
        if in_double {
            if ch == '"' {
                in_double = false;
            } else if ch == '\\' {
                if let Some(&next) = chars.peek()
                    && matches!(next, '"' | '\\' | '$' | '`')
                {
                    current.push(chars.next().unwrap_or(ch));
                } else {
                    current.push(ch);
                }
            } else {
                current.push(ch);
            }
            continue;
        }

        match ch {
            // A line continuation.
            '\\' | '`' if chars.peek() == Some(&'\n') => {
                chars.next();
            }
            '\'' => in_single = true,
            '"' => in_double = true,
            '\n' => {
                if !current.is_empty() {
                    tokens.push(ShellToken::Word(std::mem::take(&mut current)));
                }
                tokens.push(ShellToken::Op(ShellOp::Semi));
            }
            c if c.is_whitespace() => {
                if !current.is_empty() {
                    tokens.push(ShellToken::Word(std::mem::take(&mut current)));
                }
            }
            '&' if chars.peek() == Some(&'&') => {
                chars.next();
                if !current.is_empty() {
                    tokens.push(ShellToken::Word(std::mem::take(&mut current)));
                }
                tokens.push(ShellToken::Op(ShellOp::And));
            }
            // `&` in a redirection such as `2>&1` or `&>` belongs to its word.
            '&' if !current.ends_with('>') && chars.peek() != Some(&'>') => {
                if !current.is_empty() {
                    tokens.push(ShellToken::Word(std::mem::take(&mut current)));
                }
                tokens.push(ShellToken::Op(ShellOp::Background));
            }
            '|' => {
                if !current.is_empty() {
                    tokens.push(ShellToken::Word(std::mem::take(&mut current)));
                }
                if chars.peek() == Some(&'|') {
                    chars.next();
                    tokens.push(ShellToken::Op(ShellOp::Or));
                } else {
                    tokens.push(ShellToken::Op(ShellOp::Pipe));
                }
            }
            ';' => {
                if !current.is_empty() {
                    tokens.push(ShellToken::Word(std::mem::take(&mut current)));
                }
                tokens.push(ShellToken::Op(ShellOp::Semi));
            }
            _ => current.push(ch),
        }
    }

    if !current.is_empty() {
        tokens.push(ShellToken::Word(current));
    }
    tokens
}

fn split_shell_segments(tokens: &[ShellToken]) -> (Vec<Vec<String>>, Vec<ShellOp>) {
    let mut segments = Vec::new();
    let mut ops = Vec::new();
    let mut current = Vec::new();
    for tok in tokens {
        match tok {
            ShellToken::Word(w) => current.push(w.clone()),
            ShellToken::Op(op) => {
                if !current.is_empty() {
                    segments.push(std::mem::take(&mut current));
                    ops.push(*op);
                }
            }
        }
    }
    if !current.is_empty() {
        segments.push(current);
    }
    // Keep operators strictly between segments.
    if ops.len() >= segments.len() && ops.last() != Some(&ShellOp::Background) {
        ops.truncate(segments.len().saturating_sub(1));
    }
    (segments, ops)
}

fn is_setup_only_segment(seg: &[String]) -> bool {
    let Some(first) = seg.first() else {
        return true;
    };
    if first.starts_with('#') {
        return true;
    }
    let lower = first.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "cd" | "pushd" | "set-location" | "sl" | "export" | "set"
    ) {
        return true;
    }
    // PowerShell `$env:PATH = ...` or POSIX `FOO=bar`
    if lower.starts_with("$env:") || is_env_assignment(first) {
        return true;
    }
    false
}

fn is_env_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !name.as_bytes()[0].is_ascii_digit()
}

fn base_executable_name(raw: &str) -> String {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let lower = last.to_ascii_lowercase();
    for suffix in [".exe", ".cmd", ".bat", ".ps1"] {
        if let Some(stripped) = lower.strip_suffix(suffix) {
            return stripped.to_string();
        }
    }
    lower
}

fn strip_wrappers(words: &[String]) -> &[String] {
    let mut slice = words;
    loop {
        // Strip leading `FOO=bar` env assignments.
        while let Some(first) = slice.first()
            && is_env_assignment(first)
        {
            slice = &slice[1..];
        }
        let Some(first) = slice.first() else {
            return slice;
        };
        let exe = base_executable_name(first);
        match exe.as_str() {
            "env" => {
                slice = &slice[1..];
                while let Some(w) = slice.first()
                    && (w.starts_with('-') || is_env_assignment(w))
                {
                    slice = &slice[1..];
                }
            }
            "npx" | "bunx" => {
                slice = &slice[1..];
                while let Some(w) = slice.first()
                    && w.starts_with('-')
                {
                    slice = &slice[1..];
                }
            }
            "pnpm" | "yarn" if slice.get(1).is_some_and(|s| s == "exec") => {
                slice = &slice[2..];
            }
            "uv" | "poetry" if slice.get(1).is_some_and(|s| s == "run") => {
                slice = &slice[2..];
            }
            "bundle" if slice.get(1).is_some_and(|s| s == "exec") => {
                slice = &slice[2..];
            }
            "python" | "python3" | "py" if slice.get(1).is_some_and(|s| s == "-m") => {
                slice = &slice[2..];
            }
            _ => return slice,
        }
    }
}

fn classify_single_segment(words: &[String]) -> Option<(TurnCheckKind, String)> {
    let stripped = strip_wrappers(words);
    let first = stripped.first()?;
    let exe = base_executable_name(first);
    let rest = &stripped[1..];
    let sub = rest.first().map(|s| s.to_ascii_lowercase());
    let sub2 = rest.get(1).map(|s| s.to_ascii_lowercase());
    let has_flag = |flag: &str| rest.iter().any(|a| a == flag);
    // These print something or list the checks without running them.
    if [
        "--help",
        "-h",
        "--version",
        "--list",
        "--collect-only",
        "--dry-run",
    ]
    .iter()
    .any(|flag| has_flag(flag))
    {
        return None;
    }

    let kind = match exe.as_str() {
        "cargo" => {
            // Skip optional toolchain selector like `+nightly`
            let (c_sub, c_rest) = if rest.first().is_some_and(|s| s.starts_with('+')) {
                (rest.get(1).map(|s| s.to_ascii_lowercase()), &rest[1..])
            } else {
                (sub.clone(), rest)
            };
            match c_sub.as_deref() {
                Some("build" | "check") => Some(TurnCheckKind::Build),
                Some("clippy") => Some(TurnCheckKind::Lint),
                Some("fmt") => c_rest
                    .iter()
                    .any(|a| a == "--check")
                    .then_some(TurnCheckKind::Lint),
                Some("test") if has_flag("--no-run") => Some(TurnCheckKind::Build),
                Some("test") => Some(TurnCheckKind::Test),
                Some("nextest") if c_rest.get(1).is_some_and(|s| s == "run") => {
                    Some(TurnCheckKind::Test)
                }
                _ => None,
            }
        }
        "rustc" | "ninja" => Some(TurnCheckKind::Build),
        "rustfmt" => has_flag("--check").then_some(TurnCheckKind::Lint),
        "go" => match sub.as_deref() {
            Some("build") => Some(TurnCheckKind::Build),
            Some("vet") => Some(TurnCheckKind::Lint),
            Some("test") => Some(TurnCheckKind::Test),
            _ => None,
        },
        "dotnet" => match sub.as_deref() {
            Some("build") => Some(TurnCheckKind::Build),
            Some("test") => Some(TurnCheckKind::Test),
            _ => None,
        },
        "cmake" => has_flag("--build").then_some(TurnCheckKind::Build),
        "ctest" => Some(TurnCheckKind::Test),
        "mvn" | "mvnw" => match sub.as_deref() {
            Some("compile" | "package") => Some(TurnCheckKind::Build),
            Some("test" | "verify") => Some(TurnCheckKind::Test),
            _ => None,
        },
        "gradle" | "gradlew" => match sub.as_deref() {
            Some("build" | "assemble") => Some(TurnCheckKind::Build),
            Some("test" | "check") => Some(TurnCheckKind::Test),
            _ => None,
        },
        "swift" => match sub.as_deref() {
            Some("build") => Some(TurnCheckKind::Build),
            Some("test") => Some(TurnCheckKind::Test),
            _ => None,
        },
        "zig" => match (sub.as_deref(), sub2.as_deref()) {
            (Some("build"), Some("test")) => Some(TurnCheckKind::Test),
            (Some("build"), _) => Some(TurnCheckKind::Build),
            (Some("test"), _) => Some(TurnCheckKind::Test),
            _ => None,
        },
        "tsc" => {
            if has_flag("--noEmit") || has_flag("--noemit") {
                Some(TurnCheckKind::Lint)
            } else {
                Some(TurnCheckKind::Build)
            }
        }
        "vite" | "next" | "turbo" => {
            matches!(sub.as_deref(), Some("build")).then_some(TurnCheckKind::Build)
        }
        "npm" | "pnpm" | "yarn" | "bun" => match sub.as_deref() {
            Some("test") => Some(TurnCheckKind::Test),
            Some("run") => match sub2.as_deref() {
                Some(s) if s == "test" || s.starts_with("test:") => Some(TurnCheckKind::Test),
                Some("build" | "typecheck" | "check") => Some(TurnCheckKind::Build),
                Some("lint" | "format:check" | "fmt:check") => Some(TurnCheckKind::Lint),
                _ => None,
            },
            Some("build" | "typecheck" | "check") if exe != "npm" => Some(TurnCheckKind::Build),
            Some("lint") if exe != "npm" => Some(TurnCheckKind::Lint),
            _ => None,
        },
        "deno" => match sub.as_deref() {
            Some("test") => Some(TurnCheckKind::Test),
            Some("lint") => Some(TurnCheckKind::Lint),
            Some("check") => Some(TurnCheckKind::Build),
            _ => None,
        },
        "node" => has_flag("--test").then_some(TurnCheckKind::Test),
        "vitest" | "jest" | "mocha" | "pytest" | "unittest" | "rspec" | "phpunit" => {
            Some(TurnCheckKind::Test)
        }
        "playwright" => matches!(sub.as_deref(), Some("test")).then_some(TurnCheckKind::Test),
        "cypress" => matches!(sub.as_deref(), Some("run")).then_some(TurnCheckKind::Test),
        "eslint" | "oxlint" | "stylelint" | "flake8" | "pylint" | "mypy" | "pyright"
        | "basedpyright" | "golangci-lint" | "staticcheck" | "shellcheck" | "hadolint"
        | "markdownlint" | "actionlint" => Some(TurnCheckKind::Lint),
        "biome" => matches!(sub.as_deref(), Some("check" | "lint")).then_some(TurnCheckKind::Lint),
        "ruff" => match sub.as_deref() {
            Some("check") => Some(TurnCheckKind::Lint),
            Some("format") => has_flag("--check").then_some(TurnCheckKind::Lint),
            _ => None,
        },
        "prettier" | "black" => has_flag("--check").then_some(TurnCheckKind::Lint),
        "taplo" => matches!(sub.as_deref(), Some("check")).then_some(TurnCheckKind::Lint),
        "make" => matches!(sub.as_deref(), Some("test")).then_some(TurnCheckKind::Test),
        _ => None,
    }?;

    let label = truncate_clean(&stripped.join(" "), MAX_LABEL_CHARS);
    Some((kind, label))
}

fn classify_hook_name(name: &str) -> TurnCheckKind {
    let lower = name.to_ascii_lowercase();
    for tok in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
        match tok {
            "test" | "tests" | "pytest" | "jest" | "vitest" | "nextest" => {
                return TurnCheckKind::Test;
            }
            "lint" | "clippy" | "fmt" | "format" | "eslint" | "ruff" | "mypy" | "pyright"
            | "typecheck" => return TurnCheckKind::Lint,
            "build" | "check" | "compile" => return TurnCheckKind::Build,
            _ => {}
        }
    }
    TurnCheckKind::Other
}

// ---------------------------------------------------------------------------
// PR extraction & validation helpers
// ---------------------------------------------------------------------------

fn is_github_pr_create_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "mcp__github__create_pull_request" | "create_pull_request"
    )
}

fn may_emit_pull_request(tool_name: &str, action: ToolActionKind, command: &str) -> bool {
    if tool_name.to_ascii_lowercase().contains("github")
        || tool_name.to_ascii_lowercase().contains("pull_request")
    {
        return true;
    }
    if action == ToolActionKind::Shell {
        let lower = command.to_ascii_lowercase();
        return lower.contains("gh ") || lower.starts_with("gh\t") || lower.contains("github.com/");
    }
    false
}

fn is_valid_github_owner(owner: &str) -> bool {
    !owner.is_empty()
        && owner.len() <= 39
        && !owner.starts_with('-')
        && !owner.ends_with('-')
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn parse_canonical_pr_path(
    path_after_host: &str,
    title: Option<String>,
    state: Option<String>,
    source: TurnPullRequestSource,
) -> Option<TurnPullRequestRef> {
    if path_after_host.contains(['?', '#', '@', '\\'])
        || path_after_host.chars().any(char::is_whitespace)
    {
        return None;
    }
    let trimmed = path_after_host.trim_end_matches('/');
    let mut parts = trimmed.split('/');
    let (Some(owner), Some(repo), Some("pull"), Some(num_str), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return None;
    };
    if !is_valid_github_owner(owner) || !PullKey::is_valid_segment(repo) {
        return None;
    }
    if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let number = num_str.parse::<u64>().ok().filter(|n| *n >= 1)?;
    let clean_title = title
        .map(|t| truncate_clean(&t, MAX_PR_TITLE_CHARS))
        .filter(|t| !t.is_empty());
    let clean_state = state
        .map(|s| truncate_clean(&s, 24).to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    Some(TurnPullRequestRef {
        owner: owner.to_string(),
        repo: repo.to_string(),
        number,
        title: clean_title,
        state: clean_state,
        source,
    })
}

fn extract_prs_from_json(
    val: &serde_json::Value,
    source: TurnPullRequestSource,
    out: &mut Vec<TurnPullRequestRef>,
) {
    match val {
        serde_json::Value::Object(map) => {
            let title = map
                .get("title")
                .and_then(serde_json::Value::as_str)
                .map(ToString::to_string);
            let state = map
                .get("state")
                .and_then(serde_json::Value::as_str)
                .map(ToString::to_string);
            if let Some(url) = map
                .get("html_url")
                .or_else(|| map.get("url"))
                .and_then(serde_json::Value::as_str)
                && let Some(rest) = url.strip_prefix("https://github.com/")
                && let Some(pr) =
                    parse_canonical_pr_path(rest, title.clone(), state.clone(), source)
            {
                push_unique_pr(out, pr);
            } else if let Some(number) = map
                .get("number")
                .and_then(serde_json::Value::as_u64)
                .filter(|n| *n >= 1)
                && let Some(base_repo) = val.pointer("/base/repo")
            {
                let pair = if let Some(full) = base_repo
                    .get("full_name")
                    .and_then(serde_json::Value::as_str)
                {
                    full.split_once('/')
                } else {
                    base_repo
                        .pointer("/owner/login")
                        .and_then(serde_json::Value::as_str)
                        .zip(base_repo.get("name").and_then(serde_json::Value::as_str))
                };
                if let Some((owner, repo)) = pair
                    && is_valid_github_owner(owner)
                    && PullKey::is_valid_segment(repo)
                {
                    push_unique_pr(
                        out,
                        TurnPullRequestRef {
                            owner: owner.to_string(),
                            repo: repo.to_string(),
                            number,
                            title: title
                                .map(|t| truncate_clean(&t, MAX_PR_TITLE_CHARS))
                                .filter(|t| !t.is_empty()),
                            state: state
                                .map(|s| truncate_clean(&s, 24).to_ascii_lowercase())
                                .filter(|s| !s.is_empty()),
                            source,
                        },
                    );
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items.iter().take(MAX_PULL_REQUESTS * 2) {
                extract_prs_from_json(item, source, out);
            }
        }
        _ => {}
    }
}

fn push_unique_pr(list: &mut Vec<TurnPullRequestRef>, pr: TurnPullRequestRef) {
    let key = pr.identity_key();
    if let Some(existing) = list.iter_mut().find(|e| e.identity_key() == key) {
        if existing.source != TurnPullRequestSource::Linked
            && pr.source == TurnPullRequestSource::Linked
        {
            existing.source = TurnPullRequestSource::Linked;
        }
        if existing.title.is_none() && pr.title.is_some() {
            existing.title = pr.title;
        }
        if existing.state.is_none() && pr.state.is_some() {
            existing.state = pr.state;
        }
        return;
    }
    if list.len() < MAX_PULL_REQUESTS {
        list.push(pr);
    }
}

fn append_tail_bounded(buf: &mut String, chunk: &str, max_bytes: usize) {
    buf.push_str(chunk);
    if buf.len() > max_bytes {
        let mut start = buf.len() - max_bytes;
        while start < buf.len() && !buf.is_char_boundary(start) {
            start += 1;
        }
        buf.drain(..start);
    }
}

fn truncate_clean(raw: &str, max_chars: usize) -> String {
    let clean = sanitize_single_line_text(&redact_secrets(raw));
    let mut out: String = clean.chars().take(max_chars).collect();
    if clean.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn is_shell_tool_name(tool_name: &str) -> bool {
    matches!(
        tool_name.to_ascii_lowercase().as_str(),
        "run_shell" | "bash" | "shell" | "execute_command" | "run_command" | "exec_command"
    )
}

fn is_readonly_tool_name(tool_name: &str) -> bool {
    matches!(
        tool_name.to_ascii_lowercase().as_str(),
        "read_file"
            | "read"
            | "glob"
            | "grep"
            | "search_files"
            | "list_dir"
            | "ls"
            | "find_files"
            | "get_file_outline"
            | "search_symbols"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeal_protocol::{CheckpointSummary, TurnCategoryStatus, TurnChangesScope};

    #[test]
    fn command_classifier_covers_common_build_lint_test_and_rejects_prose() {
        assert_eq!(
            classify_command_checks("cargo build --workspace", true)[0].0,
            TurnCheckKind::Build
        );
        assert_eq!(
            classify_command_checks("cargo check -p zeal-core", true)[0].0,
            TurnCheckKind::Build
        );
        assert_eq!(
            classify_command_checks("cargo clippy --workspace -- -D warnings", true)[0].0,
            TurnCheckKind::Lint
        );
        assert_eq!(
            classify_command_checks("cargo fmt --all -- --check", true)[0].0,
            TurnCheckKind::Lint
        );
        // Plain mutating `cargo fmt` is NOT a verification check.
        assert!(classify_command_checks("cargo fmt --all", true).is_empty());
        assert_eq!(
            classify_command_checks("cargo test -p zeal-core", true)[0].0,
            TurnCheckKind::Test
        );
        assert_eq!(
            classify_command_checks("npm test", true)[0].0,
            TurnCheckKind::Test
        );
        assert_eq!(
            classify_command_checks("uv run pytest tests/", true)[0].0,
            TurnCheckKind::Test
        );
        assert_eq!(
            classify_command_checks("npx tsc --noEmit", true)[0].0,
            TurnCheckKind::Lint
        );
        assert_eq!(
            classify_command_checks(
                "$env:PATH = \"C:\\Users\\dev\\.cargo\\bin;$env:PATH\"; cargo test --workspace",
                true
            )[0]
            .0,
            TurnCheckKind::Test
        );

        // Prose-echoing, searching, and git commit messages must NEVER match.
        assert!(classify_command_checks("echo \"cargo test passed\"", true).is_empty());
        assert!(classify_command_checks("rg \"pytest\" crates/", true).is_empty());
        assert!(classify_command_checks("git commit -m \"tests pass\"", true).is_empty());
    }

    #[test]
    fn compound_command_honesty_on_pass_fail_and_semicolon() {
        let passed =
            classify_command_checks("cargo fmt --check && cargo clippy && cargo test", true);
        assert_eq!(passed.len(), 3);
        assert_eq!(passed[0].0, TurnCheckKind::Lint);
        assert_eq!(passed[1].0, TurnCheckKind::Lint);
        assert_eq!(passed[2].0, TurnCheckKind::Test);

        // Mixed-kind `&&` failure -> single `Other` entry (never falsely marks earlier check passed).
        let failed_mixed = classify_command_checks("cargo clippy && cargo test", false);
        assert_eq!(failed_mixed.len(), 1);
        assert_eq!(failed_mixed[0].0, TurnCheckKind::Other);

        // Same-kind `&&` failure -> single entry of that kind.
        let failed_same = classify_command_checks("cargo fmt --check && cargo clippy", false);
        assert_eq!(failed_same.len(), 1);
        assert_eq!(failed_same[0].0, TurnCheckKind::Lint);

        // The summary says that both ran without claiming to know which one failed.
        let entries = shell_check_entries("cargo clippy && cargo test", TurnCheckOutcome::Failed);
        let outcomes: Vec<_> = entries.iter().map(|e| (e.kind, e.outcome)).collect();
        assert_eq!(
            outcomes,
            [
                (TurnCheckKind::Other, TurnCheckOutcome::Failed),
                (TurnCheckKind::Lint, TurnCheckOutcome::Inconclusive),
                (TurnCheckKind::Test, TurnCheckOutcome::Inconclusive),
            ]
        );

        // The exit of these commands says nothing about the check.
        for command in [
            "cargo test\necho done",
            "cargo test &",
            "cargo test --workspace -- some_very_long_filter...",
            "cargo test --help",
        ] {
            assert!(
                classify_command_checks(command, true).is_empty(),
                "{command}"
            );
        }
        for command in [
            "cargo test 2>&1",
            "cargo test \\\n  --workspace",
            "# run them\ncargo test",
            "& cargo test",
        ] {
            assert_eq!(
                classify_command_checks(command, true)[0].0,
                TurnCheckKind::Test,
                "{command}"
            );
        }

        // Multi-command semicolon chain never attributes `Passed` to earlier commands.
        assert!(classify_command_checks("cargo clippy; cargo test", true).is_empty());
    }

    #[test]
    fn recorder_excludes_denied_commands_and_marks_stale_checks() {
        let mut rec = TurnRecorder::new(1);
        rec.record_permission_outcome("cargo test", false);
        rec.record_tool_started("c1", "run_shell", "cargo test", None, ToolActionKind::Shell);
        rec.record_tool_completed("c1", ToolCallStatus::Denied, true, "denied", None);

        // Approved test passes, then an edit occurs without re-running tests.
        rec.record_permission_outcome("cargo test -p zeal-core", true);
        rec.record_tool_started(
            "c2",
            "run_shell",
            "cargo test -p zeal-core",
            None,
            ToolActionKind::Shell,
        );
        rec.record_tool_completed("c2", ToolCallStatus::Completed, false, "ok", None);
        rec.record_edit_succeeded();

        // An external agent reports the start before the user allows a command that was
        // denied earlier, and its one-line summary hides the second line.
        rec.record_permission_outcome("cargo clippy", false);
        rec.record_tool_started("c3", "Bash", "cargo clippy", None, ToolActionKind::Shell);
        rec.record_permission_outcome("cargo clippy", true);
        rec.record_tool_completed("c3", ToolCallStatus::Failed, true, "warnings", None);
        rec.record_tool_started(
            "c4",
            "Bash",
            "cargo build true",
            Some("cwd: app\ncargo build\ntrue"),
            ToolActionKind::Shell,
        );
        rec.record_tool_completed("c4", ToolCallStatus::Completed, false, "ok", None);

        let summary = rec.finalize(
            TurnOutcome::Completed,
            None,
            &TurnUsage::default(),
            false,
            TurnChangesSummary::empty_turn_delta(),
            Vec::new(),
        );
        assert_eq!(summary.checks.len(), 2);
        assert_eq!(
            summary.category_status(TurnCheckKind::Lint),
            TurnCategoryStatus::Failed
        );
        assert_eq!(summary.checks[0].kind, TurnCheckKind::Test);
        assert_eq!(summary.checks[0].outcome, TurnCheckOutcome::Passed);
        assert!(summary.checks[0].stale);
        assert_eq!(
            summary.category_status(TurnCheckKind::Test),
            TurnCategoryStatus::PassedStale
        );
    }

    #[test]
    fn pr_extractor_validates_canonical_urls_and_json_and_deduplicates() {
        let output = r#"Created PR: https://github.com/Acme/Zeal/pull/99
Duplicate: https://github.com/acme/zeal/pull/99
Bad host: https://evil.example/Acme/Zeal/pull/100
Bad creds: https://user@github.com/Acme/Zeal/pull/101
Bad zero: https://github.com/Acme/Zeal/pull/0"#;
        let prs = extract_validated_github_prs(output, TurnPullRequestSource::ObservedInToolOutput);
        assert_eq!(prs.len(), 1);
        assert_eq!(prs[0].owner, "Acme");
        assert_eq!(prs[0].repo, "Zeal");
        assert_eq!(prs[0].number, 99);
        assert_eq!(prs[0].url(), "https://github.com/Acme/Zeal/pull/99");

        let json_out = r#"{"html_url":"https://github.com/Acme/Zeal/pull/42","title":"Fix bug","state":"open"}"#;
        let json_prs = extract_validated_github_prs(json_out, TurnPullRequestSource::Linked);
        assert_eq!(json_prs.len(), 1);
        assert_eq!(json_prs[0].number, 42);
        assert_eq!(json_prs[0].title.as_deref(), Some("Fix bug"));
        assert_eq!(json_prs[0].state.as_deref(), Some("open"));
    }

    #[test]
    fn reconcile_interrupted_summary_recovers_unclosed_turn_with_aborted_check() {
        let events = vec![
            EventEnvelope {
                session_id: "s1".to_string(),
                seq: 1,
                event: ServerEvent::UserMessage {
                    content: "fix tests".to_string(),
                },
            },
            EventEnvelope {
                session_id: "s1".to_string(),
                seq: 2,
                event: ServerEvent::AgentStateChanged {
                    state: "streaming".to_string(),
                },
            },
            EventEnvelope {
                session_id: "s1".to_string(),
                seq: 3,
                event: ServerEvent::CheckpointCreated {
                    checkpoint: CheckpointSummary {
                        checkpoint_id: "cp-1".to_string(),
                        kind: CheckpointKind::Turn,
                        summary: "fix tests".to_string(),
                        created_at: 100,
                        skipped_files: 0,
                    },
                },
            },
            EventEnvelope {
                session_id: "s1".to_string(),
                seq: 4,
                event: ServerEvent::ToolCallStarted {
                    call_id: "call-1".to_string(),
                    tool_name: "run_shell".to_string(),
                    input_summary: "cargo test".to_string(),
                    target: None,
                    detail: None,
                },
            },
            EventEnvelope {
                session_id: "s1".to_string(),
                seq: 5,
                event: ServerEvent::UsageUpdated {
                    input_tokens: Some(500),
                    cached_tokens: None,
                    output_tokens: Some(120),
                    cost_micros: Some(1500),
                    context_window_tokens: None,
                },
            },
        ];

        let summary = reconcile_interrupted_summary(&events).expect("interrupted summary");
        assert_eq!(summary.turn_seq, 1);
        assert_eq!(summary.outcome, TurnOutcome::Interrupted);
        assert_eq!(summary.elapsed_ms, None);
        assert!(summary.usage.incomplete);
        assert_eq!(summary.usage.total_tokens(), Some(620));
        assert_eq!(summary.checkpoint_id.as_deref(), Some("cp-1"));
        assert!(matches!(
            summary.changes.scope,
            TurnChangesScope::Unavailable { .. }
        ));
        assert_eq!(summary.checks.len(), 1);
        assert_eq!(summary.checks[0].kind, TurnCheckKind::Test);
        assert_eq!(summary.checks[0].outcome, TurnCheckOutcome::Aborted);

        // A prompt that is still queued does not hide the turn that ran, and the turn that
        // runs a queued prompt is attributed to that prompt.
        let event = |seq, event| EventEnvelope {
            session_id: "s1".to_string(),
            seq,
            event,
        };
        let user = |seq| {
            event(
                seq,
                ServerEvent::UserMessage {
                    content: "queued".to_string(),
                },
            )
        };
        let state = |seq, state: &str| {
            event(
                seq,
                ServerEvent::AgentStateChanged {
                    state: state.to_string(),
                },
            )
        };
        let mut queued = events;
        queued.push(user(6));
        let first = reconcile_interrupted_summary(&queued).expect("first turn");
        assert_eq!(first.turn_seq, 1);
        queued.push(event(
            7,
            ServerEvent::TurnSummary {
                summary: Box::new(first),
            },
        ));
        queued.push(state(8, "idle"));
        assert!(reconcile_interrupted_summary(&queued).is_none());
        queued.push(state(9, "streaming"));
        let second = reconcile_interrupted_summary(&queued).expect("queued turn");
        assert_eq!(second.turn_seq, 6);
    }
}
