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
use zeal_protocol::HookStage;
use zeal_sandbox::{SandboxPolicy, SandboxRunner};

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
    pre_merge: Vec<RawHook>,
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
            (HookStage::PreMerge, raw.pre_merge),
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
    if matches!(stage, HookStage::OnStop | HookStage::PreMerge) && !raw.tools.is_empty() {
        return Err(format!(
            "{label}: `tools` does not apply to {}",
            stage.as_str()
        ));
    }
    if stage != HookStage::OnStop && raw.max_attempts.is_some() {
        return Err(format!("{label}: `max_attempts` applies only to on_stop"));
    }
    let (default_secs, max_secs) = match stage {
        HookStage::PreTool => (30, 120),
        HookStage::PostEdit => (60, 600),
        HookStage::OnStop => (600, 3600),
        HookStage::PreMerge => (120, 1800),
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
/// directly, never through a shell, without `ZEAL_*` variables or known provider
/// API credentials.
///
/// Hooks are the user's own programs and run without a sandbox; see [`run_hook_in`].
pub async fn run_hook(
    hook: &Hook,
    context: HookContext<'_>,
    on_spawn: Option<&ChildPidCallback>,
    cancel: &CancellationToken,
) -> HookOutcome {
    run_hook_in(hook, context, &SandboxPolicy::off(), on_spawn, cancel).await
}

/// Like [`run_hook`], within the limits of `sandbox`.
pub(crate) async fn run_hook_in(
    hook: &Hook,
    context: HookContext<'_>,
    sandbox: &SandboxPolicy,
    on_spawn: Option<&ChildPidCallback>,
    cancel: &CancellationToken,
) -> HookOutcome {
    run_hook_in_with_env(
        hook,
        context,
        sandbox,
        std::env::vars_os().collect(),
        on_spawn,
        cancel,
    )
    .await
}

async fn run_hook_in_with_env(
    hook: &Hook,
    context: HookContext<'_>,
    sandbox: &SandboxPolicy,
    base_env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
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
    let env = zeal_agents::process::scrubbed_tool_env(base_env);
    let mut child = match SandboxRunner::spawn_with_env_os(&mut cmd, env, sandbox) {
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
    redactor: zeal_protocol::StreamRedactor,
    buf: String,
    truncated: bool,
}

impl OutputTail {
    fn push(&mut self, chunk: &[u8]) {
        let piece = self.redactor.push(chunk);
        self.append_redacted(&piece);
    }

    fn append_redacted(&mut self, piece: &str) {
        if piece.is_empty() {
            return;
        }
        self.buf.push_str(piece);
        if self.buf.len() > MAX_OUTPUT_BYTES {
            let cut = next_char_boundary(&self.buf, self.buf.len() - MAX_OUTPUT_BYTES);
            self.buf.drain(..cut);
            self.truncated = true;
        }
    }

    fn text(&self) -> String {
        let mut out = self.buf.clone();
        let mut tail_redactor = self.redactor.clone();
        out.push_str(&tail_redactor.finish());
        let mut truncated = self.truncated;
        if out.len() > MAX_OUTPUT_BYTES {
            let cut = next_char_boundary(&out, out.len() - MAX_OUTPUT_BYTES);
            out.drain(..cut);
            truncated = true;
        }
        let marker = if truncated {
            "[earlier output omitted]\n"
        } else {
            ""
        };
        format!("{marker}{}", out.trim())
    }
}

fn next_char_boundary(s: &str, mut idx: usize) -> usize {
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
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

    #[tokio::test]
    async fn a_hook_in_a_sandbox_gets_its_limits() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let temp = dir.path().join("private-temp");
        let policy = SandboxPolicy::for_workspace(
            zeal_protocol::SandboxMode::WorkspaceWrite,
            dir.path().to_path_buf(),
            temp,
        );
        let command = if cfg!(windows) {
            vec!["cmd", "/C", "echo %TEMP%"]
        } else {
            vec!["sh", "-c", "echo $TMPDIR"]
        };
        let mut hook = Hook {
            stage: HookStage::OnStop,
            source: HookSource::Project,
            name: "gate".to_string(),
            command: command.into_iter().map(str::to_string).collect(),
            tools: Vec::new(),
            timeout: Duration::from_secs(30),
            max_attempts: 1,
        };
        let context = HookContext {
            session_id: "s1",
            workspace_root: dir.path(),
            tool: None,
        };
        let cancel = CancellationToken::new();
        let outcome = run_hook_in(&hook, context, &policy, None, &cancel).await;
        assert!(outcome.ok, "{}", outcome.detail);
        assert!(
            outcome.detail.contains("private-temp"),
            "{}",
            outcome.detail
        );

        // A sandbox that cannot be set up stops the program from starting.
        let marker = dir.path().join("started");
        hook.command = if cfg!(windows) {
            vec!["cmd".into(), "/C".into(), "mkdir started".into()]
        } else {
            vec!["mkdir".into(), "started".into()]
        };
        let missing = SandboxPolicy {
            workspace_root: dir.path().join("missing"),
            ..policy
        };
        let outcome = run_hook_in(&hook, context, &missing, None, &cancel).await;
        assert!(!outcome.ok);
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn hooks_and_verification_gates_withhold_provider_credentials() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let command = if cfg!(windows) {
            vec![
                "cmd",
                "/C",
                "echo ant=%ANTHROPIC_API_KEY% oai=%OPENAI_API_KEY% tok=%ZEAL_CONTROL_TOKEN% ok=%HOOK_KEEP%",
            ]
        } else {
            vec![
                "sh",
                "-c",
                "echo ant=$ANTHROPIC_API_KEY oai=$OPENAI_API_KEY tok=$ZEAL_CONTROL_TOKEN ok=$HOOK_KEEP",
            ]
        };
        let hook = Hook {
            stage: HookStage::OnStop,
            source: HookSource::Project,
            name: "verification_gate".to_string(),
            command: command.into_iter().map(str::to_string).collect(),
            tools: Vec::new(),
            timeout: Duration::from_secs(30),
            max_attempts: 1,
        };
        let context = HookContext {
            session_id: "s1",
            workspace_root: dir.path(),
            tool: None,
        };
        let mut base_env: Vec<(std::ffi::OsString, std::ffi::OsString)> =
            std::env::vars_os().collect();
        base_env.retain(|(k, _)| {
            !k.eq_ignore_ascii_case("ANTHROPIC_API_KEY")
                && !k.eq_ignore_ascii_case("OPENAI_API_KEY")
                && !k.eq_ignore_ascii_case("ZEAL_CONTROL_TOKEN")
                && !k.eq_ignore_ascii_case("HOOK_KEEP")
        });
        base_env.push(("ANTHROPIC_API_KEY".into(), "synth-ant".into()));
        base_env.push(("OPENAI_API_KEY".into(), "synth-oai".into()));
        base_env.push(("ZEAL_CONTROL_TOKEN".into(), "synth-tok".into()));
        base_env.push(("HOOK_KEEP".into(), "present".into()));

        let cancel = CancellationToken::new();
        let outcome = run_hook_in_with_env(
            &hook,
            context,
            &SandboxPolicy::off(),
            base_env,
            None,
            &cancel,
        )
        .await;
        assert!(outcome.ok, "{}", outcome.detail);
        assert!(
            !outcome.detail.contains("synth-ant"),
            "ANTHROPIC_API_KEY leaked: {}",
            outcome.detail
        );
        assert!(
            !outcome.detail.contains("synth-oai"),
            "OPENAI_API_KEY leaked: {}",
            outcome.detail
        );
        assert!(
            !outcome.detail.contains("synth-tok"),
            "ZEAL_CONTROL_TOKEN leaked: {}",
            outcome.detail
        );
        assert!(
            outcome.detail.contains("ok=present"),
            "benign env missing: {}",
            outcome.detail
        );
    }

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

    fn assert_no_8char_piece(output: &str, variable_part: &str, context: &str) {
        let bytes = variable_part.as_bytes();
        assert!(bytes.len() >= 8);
        for window in bytes.windows(8) {
            let piece = std::str::from_utf8(window).expect("ascii");
            assert!(
                !output.contains(piece),
                "{context}: leaked 8-char piece {piece:?} in output"
            );
        }
    }

    #[test]
    fn output_tail_redacts_every_secret_format_at_every_split_offset() {
        let cases: &[(&str, &str, &str)] = &[
            (
                "sk-ant",
                "sk-ant-AbCdEfGhIjKlMnOpQrStUvWxYz012345",
                "AbCdEfGhIjKlMnOpQrStUvWxYz012345",
            ),
            (
                "sk",
                "sk-ZzYyXxWwVvUuTtSsRrQqPpOoNnMm1234",
                "ZzYyXxWwVvUuTtSsRrQqPpOoNnMm1234",
            ),
            (
                "ghp",
                "ghp_1234567890AbCdEfGhIjKlMnOpQrStUv",
                "1234567890AbCdEfGhIjKlMnOpQrStUv",
            ),
            (
                "aiza",
                "AIzaSyDummyKeyValue9876543210AbCdEf",
                "SyDummyKeyValue9876543210AbCdEf",
            ),
            (
                "bearer",
                "Bearer MySuperSecretBearerToken987654321",
                "MySuperSecretBearerToken987654321",
            ),
            (
                "hex64",
                "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            ),
            (
                "pem",
                "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAsecretBodyPayload0123456789\n-----END RSA PRIVATE KEY-----",
                "MIIEowIBAAKCAQEAsecretBodyPayload0123456789",
            ),
        ];

        // Test every secret split at every byte offset across:
        // (a) the compaction boundary (~20480 bytes) in a >40 KiB stream, and
        // (b) a read boundary near the retained tail (~32768 bytes) in a >40 KiB stream.
        for &(name, secret, variable) in cases {
            for &boundary in &[MAX_OUTPUT_BYTES + 4096, 32 * 1024] {
                for split in 1..secret.len() {
                    let prefix_marker = "BEFORE_MARK ";
                    let suffix_marker = " AFTER_MARK\n";
                    let pad_before = boundary - split - prefix_marker.len();
                    let total_target: usize = 42 * 1024;
                    let pad_after = total_target.saturating_sub(
                        pad_before + prefix_marker.len() + secret.len() + suffix_marker.len(),
                    );

                    let mut stream = Vec::with_capacity(total_target + 128);
                    // Use lines of spaces+plain letters so filler is never a giant token run.
                    let line = "plain output line for padding text.\n";
                    while stream.len() + line.len() <= pad_before {
                        stream.extend_from_slice(line.as_bytes());
                    }
                    while stream.len() < pad_before {
                        stream.push(b' ');
                    }
                    stream.extend_from_slice(prefix_marker.as_bytes());
                    stream.extend_from_slice(secret.as_bytes());
                    stream.extend_from_slice(suffix_marker.as_bytes());
                    while stream.len() + line.len()
                        <= pad_before
                            + prefix_marker.len()
                            + secret.len()
                            + suffix_marker.len()
                            + pad_after
                    {
                        stream.extend_from_slice(line.as_bytes());
                    }

                    let mut tail = OutputTail::default();
                    for chunk in stream.chunks(4096) {
                        tail.push(chunk);
                    }
                    let text = tail.text();
                    assert_no_8char_piece(
                        &text,
                        variable,
                        &format!("{name} boundary={boundary} split={split}"),
                    );
                    if boundary == 32 * 1024 {
                        assert!(
                            text.contains("BEFORE_MARK") && text.contains("AFTER_MARK"),
                            "{name} split={split}: surrounding text missing"
                        );
                    }
                }
            }
        }

        // Runaway delimiter-less token over cap is replaced with [REDACTED] and resumes after delimiter.
        let mut tail = OutputTail::default();
        let mut stream = b"start ".to_vec();
        stream.extend(std::iter::repeat_n(b'q', 5000));
        stream.extend_from_slice(b" end");
        for chunk in stream.chunks(512) {
            tail.push(chunk);
        }
        let text = tail.text();
        assert!(text.contains("start [REDACTED] end"), "got: {text}");
    }

    #[test]
    fn output_tail_handles_split_pem_end_marker_and_unclosed_pem() {
        let header = "-----BEGIN RSA PRIVATE KEY-----\n";
        let body = "MIIEowIBAAKCAQEAsecretPemBody9876543210\n";
        let footer = "-----END RSA PRIVATE KEY-----";

        // Split the END marker at every byte offset across a 4096-byte read boundary
        // after >20 KiB of PEM body so compaction has already fired while inside PEM.
        for split in 1..footer.len() {
            let mut stream = Vec::new();
            stream.extend_from_slice(b"BEFORE_PEM\n");
            stream.extend_from_slice(header.as_bytes());
            let target_footer_start = 24 * 1024 - split;
            while stream.len() + body.len() <= target_footer_start {
                stream.extend_from_slice(body.as_bytes());
            }
            while stream.len() < target_footer_start {
                stream.push(b'A');
            }
            stream.extend_from_slice(footer.as_bytes());
            stream.extend_from_slice(b"\nAFTER_PEM_SURVIVES\n");

            let mut tail = OutputTail::default();
            for chunk in stream.chunks(4096) {
                tail.push(chunk);
            }
            let text = tail.text();
            assert_no_8char_piece(
                &text,
                "MIIEowIBAAKCAQEAsecretPemBody9876543210",
                &format!("pem end split={split}"),
            );
            assert!(
                text.contains("AFTER_PEM_SURVIVES"),
                "pem end split={split}: text after PEM must survive, got: {text}"
            );
        }

        // Unclosed PEM block hides until EOF with bounded memory.
        let mut tail = OutputTail::default();
        tail.push(b"BEFORE_UNCLOSED\n");
        tail.push(header.as_bytes());
        for _ in 0..1500 {
            tail.push(body.as_bytes());
        }
        let text = tail.text();
        assert_no_8char_piece(
            &text,
            "MIIEowIBAAKCAQEAsecretPemBody9876543210",
            "unclosed pem",
        );
        assert!(
            text.contains("BEFORE_UNCLOSED"),
            "before text missing: {text}"
        );
        assert!(
            text.contains("[REDACTED]"),
            "redacted marker missing: {text}"
        );
        assert!(text.len() <= MAX_OUTPUT_BYTES + 64);
    }

    #[test]
    fn output_tail_preserves_multibyte_utf8_split_across_reads() {
        for glyph in ["🦀", "€"] {
            let glyph_bytes = glyph.as_bytes();
            for split in 1..glyph_bytes.len() {
                let mut stream = Vec::new();
                let line = "ascii padding line.\n";
                let target_pos = 36 * 1024 - split;
                while stream.len() + line.len() <= target_pos {
                    stream.extend_from_slice(line.as_bytes());
                }
                while stream.len() < target_pos {
                    stream.push(b' ');
                }
                stream.extend_from_slice(glyph_bytes);
                stream.extend_from_slice(b" TAIL_OK\n");

                let mut tail = OutputTail::default();
                for chunk in stream.chunks(4096) {
                    tail.push(chunk);
                }
                let text = tail.text();
                assert!(
                    !text.contains('\u{FFFD}'),
                    "glyph={glyph} split={split}: replacement char appeared"
                );
                assert!(
                    text.contains(glyph) && text.contains("TAIL_OK"),
                    "glyph={glyph} split={split}: glyph missing"
                );
            }
        }
    }
}
