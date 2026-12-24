//! Lifecycle hooks: configuration from `hooks.toml` and execution (§8.2).

use crate::permissions::redact_secrets;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use zeal_agents::ChildPidCallback;
use zeal_agents::process::{ManagedChild, apply_scrubbed_env};
use zeal_protocol::HookStage;

const MAX_HOOKS_PER_STAGE: usize = 16;
const DEFAULT_MAX_ATTEMPTS: u32 = 3;
const MAX_ATTEMPTS_LIMIT: u32 = 10;

/// Combined stdout and stderr kept from one run. The end is kept, because that is
/// where compilers and test runners print their summary.
const MAX_OUTPUT_BYTES: usize = 16 * 1024;

/// How long to wait for the pipes to close after the process tree was killed.
const PIPE_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// Which file a hook came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HookSource {
    /// The user's own `hooks.toml` in the Zeal config directory.
    Global,
    /// A trusted repository's `.zeal/hooks.toml`.
    Project,
}

/// One validated hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hook {
    pub stage: HookStage,
    pub source: HookSource,
    pub name: String,
    /// Program and arguments. Never passed through a shell.
    pub command: Vec<String>,
    /// Tool names or action kinds this hook applies to; empty means all.
    pub tools: Vec<String>,
    pub timeout: Duration,
    /// How often an `on_stop` gate may fail in one turn before the turn fails.
    pub max_attempts: u32,
}

/// Hooks of all stages in the order they run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookSet {
    pub hooks: Vec<Hook>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawHooks {
    pre_tool: Vec<RawHook>,
    post_edit: Vec<RawHook>,
    on_stop: Vec<RawHook>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHook {
    name: String,
    command: Vec<String>,
    #[serde(default)]
    tools: Vec<String>,
    timeout_secs: Option<u64>,
    max_attempts: Option<u32>,
}

impl HookSet {
    /// Loads the user's own `hooks.toml` from `config_dir`. A missing file means no
    /// hooks; an unreadable or invalid one is an error, because silently dropping a
    /// guard would loosen policy.
    pub fn load_global(config_dir: &Path) -> Result<Self, String> {
        let path = config_dir.join("hooks.toml");
        match fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text, HookSource::Global)
                .map_err(|err| format!("{}: {err}", path.display())),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(format!("{}: {err}", path.display())),
        }
    }

    /// Parses and validates a `hooks.toml` document.
    pub fn parse(text: &str, source: HookSource) -> Result<Self, String> {
        let raw: RawHooks = toml::from_str(text).map_err(|err| err.to_string())?;
        let mut hooks = Vec::new();
        for (stage, entries) in [
            (HookStage::PreTool, raw.pre_tool),
            (HookStage::PostEdit, raw.post_edit),
            (HookStage::OnStop, raw.on_stop),
        ] {
            if entries.len() > MAX_HOOKS_PER_STAGE {
                return Err(format!(
                    "more than {MAX_HOOKS_PER_STAGE} {} hooks",
                    stage.as_str()
                ));
            }
            for entry in entries {
                hooks.push(validate(stage, source, entry)?);
            }
        }
        Ok(Self { hooks })
    }

    /// Appends the hooks of `other` after the existing ones.
    pub fn extend(&mut self, other: Self) {
        self.hooks.extend(other.hooks);
    }

    /// Returns the hooks of `stage` in order.
    pub fn stage(&self, stage: HookStage) -> impl Iterator<Item = &Hook> {
        self.hooks.iter().filter(move |hook| hook.stage == stage)
    }
}

impl Hook {
    /// Returns `true` if the hook applies to a tool with this name and action kind.
    #[must_use]
    pub fn applies_to(&self, tool_name: &str, action: &str) -> bool {
        self.tools.is_empty()
            || self
                .tools
                .iter()
                .any(|t| t.eq_ignore_ascii_case(tool_name) || t.eq_ignore_ascii_case(action))
    }
}

fn validate(stage: HookStage, source: HookSource, raw: RawHook) -> Result<Hook, String> {
    let label = format!("{} hook '{}'", stage.as_str(), raw.name);
    if raw.name.is_empty()
        || raw.name.len() > 64
        || !raw
            .name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(format!(
            "{label}: name must be 1-64 letters, digits, '-', '_' or '.'"
        ));
    }
    if raw
        .command
        .first()
        .is_none_or(|program| program.trim().is_empty())
    {
        return Err(format!("{label}: command must name a program"));
    }
    if stage == HookStage::OnStop && !raw.tools.is_empty() {
        return Err(format!("{label}: `tools` does not apply to on_stop"));
    }
    if stage != HookStage::OnStop && raw.max_attempts.is_some() {
        return Err(format!("{label}: `max_attempts` applies only to on_stop"));
    }
    let (default_secs, max_secs) = match stage {
        HookStage::PreTool => (30, 120),
        HookStage::PostEdit => (60, 600),
        HookStage::OnStop => (600, 3600),
    };
    let secs = raw.timeout_secs.unwrap_or(default_secs);
    if !(1..=max_secs).contains(&secs) {
        return Err(format!("{label}: timeout_secs must be 1-{max_secs}"));
    }
    let max_attempts = raw.max_attempts.unwrap_or(DEFAULT_MAX_ATTEMPTS);
    if !(1..=MAX_ATTEMPTS_LIMIT).contains(&max_attempts) {
        return Err(format!(
            "{label}: max_attempts must be 1-{MAX_ATTEMPTS_LIMIT}"
        ));
    }
    Ok(Hook {
        stage,
        source,
        name: raw.name,
        command: raw.command,
        tools: raw.tools,
        timeout: Duration::from_secs(secs),
        max_attempts,
    })
}

/// What a hook is told about the event that triggered it.
#[derive(Debug, Clone, Copy)]
pub struct HookContext<'a> {
    pub session_id: &'a str,
    pub workspace_root: &'a Path,
    /// Tool name and input; `None` for `on_stop`.
    pub tool: Option<(&'a str, &'a Value)>,
}

/// Result of one hook run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookOutcome {
    /// `true` only if the program ran and exited with code 0.
    pub ok: bool,
    /// Why the hook failed, if it did, followed by its redacted output.
    pub detail: String,
}

/// Runs `hook` in the workspace and waits until its whole process tree is gone.
///
/// The event is written to stdin as one JSON object. The program is started
/// directly, never through a shell, without `ZEAL_*` variables.
pub async fn run_hook(
    hook: &Hook,
    context: HookContext<'_>,
    on_spawn: Option<&ChildPidCallback>,
    cancel: &CancellationToken,
) -> HookOutcome {
    let failed = |reason: String| HookOutcome {
        ok: false,
        detail: reason,
    };
    let Some((program, args)) = hook.command.split_first() else {
        return failed("command is empty".to_string());
    };
    let mut cmd = Command::new(resolve_program(program, context.workspace_root));
    cmd.args(args)
        .current_dir(context.workspace_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_scrubbed_env(&mut cmd);
    #[cfg(windows)]
    {
        // The daemon has no console, so every console program would open a window.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = match ManagedChild::spawn(&mut cmd) {
        Ok(child) => child,
        Err(err) => return failed(format!("could not start '{program}': {err}")),
    };
    // Registered before the hook receives any input (D18).
    if let (Some(on_spawn), Some(pid)) = (on_spawn, child.id()) {
        on_spawn(pid);
    }

    let mut event = json!({
        "event": hook.stage.as_str(),
        "session_id": context.session_id,
        "workspace_root": context.workspace_root.to_string_lossy(),
    });
    if let Some((name, input)) = context.tool {
        event["tool_name"] = json!(name);
        event["tool_input"] = input.clone();
    }
    let stdin = child.child_mut().stdin.take();
    let writer = tokio::spawn(async move {
        if let Some(mut stdin) = stdin {
            // A hook that ignores its input closes the pipe early.
            let _ = stdin.write_all(format!("{event}\n").as_bytes()).await;
        }
    });

    let output = Arc::new(Mutex::new(OutputTail::default()));
    let stdout = child.child_mut().stdout.take();
    let stderr = child.child_mut().stderr.take();
    let readers = {
        let output = Arc::clone(&output);
        tokio::spawn(async move {
            tokio::join!(drain(stdout, &output), drain(stderr, &output));
        })
    };

    let failure = tokio::select! {
        status = child.wait() => match status {
            Ok(status) if status.success() => None,
            Ok(status) => Some(match status.code() {
                Some(code) => format!("exit code {code}"),
                None => status.to_string(),
            }),
            Err(err) => Some(format!("could not wait for the hook: {err}")),
        },
        () = tokio::time::sleep(hook.timeout) => {
            Some(format!("timed out after {}s", hook.timeout.as_secs()))
        }
        () = cancel.cancelled() => Some("cancelled".to_string()),
    };
    // Also ends background processes the hook left behind; they hold the pipes open.
    child.kill_tree();
    writer.abort();
    let abort_readers = readers.abort_handle();
    if tokio::time::timeout(PIPE_CLOSE_TIMEOUT, readers)
        .await
        .is_err()
    {
        abort_readers.abort();
    }

    let text = output.lock().map(|tail| tail.text()).unwrap_or_default();
    let detail = match &failure {
        Some(reason) if text.is_empty() => reason.clone(),
        Some(reason) => format!("{reason}\n{text}"),
        None => text,
    };
    HookOutcome {
        ok: failure.is_none(),
        detail: redact_secrets(&detail),
    }
}

/// Last [`MAX_OUTPUT_BYTES`] of a hook's redacted output, kept bounded while reading.
#[derive(Default)]
struct OutputTail {
    buf: String,
    truncated: bool,
    in_pem: bool,
}

impl OutputTail {
    fn push(&mut self, chunk: &[u8]) {
        let piece = String::from_utf8_lossy(chunk);
        if self.in_pem {
            if let Some(after_end) = find_pem_end(&piece) {
                self.in_pem = false;
                self.buf.push_str(&piece[after_end..]);
            }
        } else {
            self.buf.push_str(&piece);
        }
        // Compact once we exceed the retention window plus a chunk margin so
        // secrets crossing chunk or cut boundaries are redacted before trimming.
        if self.buf.len() > MAX_OUTPUT_BYTES + 4096 {
            self.compact();
        }
    }

    fn compact(&mut self) {
        if has_unclosed_pem(&self.buf) {
            self.in_pem = true;
        }
        self.buf = redact_secrets(&self.buf);
        if self.buf.len() > MAX_OUTPUT_BYTES {
            let cut = next_char_boundary(&self.buf, self.buf.len() - MAX_OUTPUT_BYTES);
            self.buf.drain(..cut);
            self.truncated = true;
        }
    }

    fn text(&self) -> String {
        let mut redacted = redact_secrets(&self.buf);
        let mut truncated = self.truncated;
        if redacted.len() > MAX_OUTPUT_BYTES {
            let cut = next_char_boundary(&redacted, redacted.len() - MAX_OUTPUT_BYTES);
            redacted.drain(..cut);
            truncated = true;
        }
        let marker = if truncated {
            "[earlier output omitted]\n"
        } else {
            ""
        };
        format!("{marker}{}", redacted.trim())
    }
}

fn next_char_boundary(s: &str, mut idx: usize) -> usize {
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

fn has_unclosed_pem(s: &str) -> bool {
    let Some(start) = s.rfind("-----BEGIN ") else {
        return false;
    };
    let tail = &s[start..];
    let Some(marker) = tail.find("PRIVATE KEY-----") else {
        return false;
    };
    find_pem_end(&tail[marker + "PRIVATE KEY-----".len()..]).is_none()
}

fn find_pem_end(s: &str) -> Option<usize> {
    let close = s.find("-----END ")?;
    let after_end = &s[close + 5..];
    let final_dashes = after_end.find("-----")?;
    Some(close + 5 + final_dashes + 5)
}

/// Reads `pipe` to its end, so the hook never blocks on a full pipe.
async fn drain<R: AsyncRead + Unpin>(pipe: Option<R>, output: &Mutex<OutputTail>) {
    let Some(mut pipe) = pipe else { return };
    let mut buf = [0u8; 4096];
    while let Ok(n) = pipe.read(&mut buf).await {
        if n == 0 {
            break;
        }
        if let Ok(mut tail) = output.lock() {
            tail.push(&buf[..n]);
        }
    }
}

/// Resolves the program of a hook: a path is relative to the workspace, a bare name
/// is searched on `PATH`.
///
/// On Windows a name without an extension also finds `.cmd` and `.bat` files, so
/// `["npm", "test"]` works on every platform. The workspace is never searched for a
/// bare name.
fn resolve_program(program: &str, workspace_root: &Path) -> PathBuf {
    let path = Path::new(program);
    let is_path = path.components().count() > 1 || program.contains(['/', '\\']);
    if cfg!(windows) && path.extension().is_none() {
        let dirs: Vec<PathBuf> = if is_path {
            vec![workspace_root.to_path_buf()]
        } else {
            std::env::var_os("PATH")
                .map(|paths| std::env::split_paths(&paths).collect())
                .unwrap_or_default()
        };
        let found = dirs
            .iter()
            .filter(|dir| dir.is_absolute())
            .flat_map(|dir| ["exe", "cmd", "bat"].map(|ext| dir.join(path).with_extension(ext)))
            .find(|candidate| candidate.is_file());
        if let Some(found) = found {
            return found;
        }
    }
    if is_path {
        workspace_root.join(path)
    } else {
        path.to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_tail_redacts_secrets_crossing_chunk_and_cut_boundaries() {
        let mut tail = OutputTail::default();
        let hex = "ab".repeat(32); // 64-char hex token
        let sk = format!("sk-ant-{}", "z9".repeat(10));

        // 1. Secret crossing the 16 KiB cut boundary (half evicted, half retained).
        let filler_before = "x".repeat(4096);
        tail.push(filler_before.as_bytes());
        tail.push(b" ");
        // Place `hex` and `sk` right at the boundary that will be cut once 16 KiB follows.
        tail.push(&hex.as_bytes()[..20]);
        tail.push(&hex.as_bytes()[20..]); // also crosses a chunk boundary
        tail.push(b" ");
        tail.push(&sk.as_bytes()[..10]);
        tail.push(&sk.as_bytes()[10..]);
        tail.push(b"\n");
        // Push almost 16 KiB so the cut lands right inside `sk` if not redacted first.
        let after = "y".repeat(MAX_OUTPUT_BYTES - 12);
        for chunk in after.as_bytes().chunks(4096) {
            tail.push(chunk);
        }

        let text = tail.text();
        assert!(
            !text.contains(&sk[18..]),
            "sk tail leaked: {}",
            &text[..text.len().min(200)]
        );
        assert!(!text.contains("sk-ant-"), "sk prefix leaked");
        assert!(text.len() <= MAX_OUTPUT_BYTES + 64);
    }
}
