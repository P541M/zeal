//! Generic ACP v1 JSON-RPC 2.0 stdio client adapter (`agy acp`, `gemini`, `opencode`, custom).

use crate::process::{PROVIDER_CREDENTIAL_ENV_VARS, resolve_cli, scrubbed_child_env_allowing};
use crate::spawn_agent_with_env;
use crate::{
    AgentBackend, AgentError, BackendEvent, BackendPermissionQuery, BackendPermissionReply,
    BackendTurnRequest, ChildPidCallback, PermissionCallback,
};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use zeal_protocol::BackendKind;

/// Wait for an answer or cancellation unless the caller sets a finite timeout.
pub const DEFAULT_ACP_PERMISSION_TIMEOUT: Duration = Duration::MAX;

/// Configuration for a single ACP agent executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpAgentConfig {
    pub name: String,
    pub command: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub permission_timeout: Duration,
}

/// Built-in ACP presets for Antigravity (`agy`), Gemini CLI, and OpenCode.
#[must_use]
pub fn builtin_acp_presets() -> Vec<AcpAgentConfig> {
    vec![
        AcpAgentConfig {
            name: "agy".to_string(),
            command: PathBuf::from("agy"),
            args: vec!["acp".to_string()],
            env: Vec::new(),
            permission_timeout: DEFAULT_ACP_PERMISSION_TIMEOUT,
        },
        AcpAgentConfig {
            name: "gemini".to_string(),
            command: PathBuf::from("gemini"),
            args: vec!["--experimental-acp".to_string()],
            env: Vec::new(),
            permission_timeout: DEFAULT_ACP_PERMISSION_TIMEOUT,
        },
        AcpAgentConfig {
            name: "opencode".to_string(),
            command: PathBuf::from("opencode"),
            args: vec!["acp".to_string()],
            env: Vec::new(),
            permission_timeout: DEFAULT_ACP_PERMISSION_TIMEOUT,
        },
    ]
}

/// Generic [`AgentBackend`] driving any ACP v1 JSON-RPC 2.0 stdio agent.
#[derive(Debug, Clone)]
pub struct AcpBackend {
    config: AcpAgentConfig,
    startup_timeout: Duration,
}

impl AcpBackend {
    /// Creates a new [`AcpBackend`] using `config`.
    #[must_use]
    pub fn new(config: AcpAgentConfig) -> Self {
        Self {
            config,
            startup_timeout: crate::DEFAULT_STARTUP_TIMEOUT,
        }
    }

    /// Overrides the startup handshake timeout (`initialize`, `session/new|load`).
    #[must_use]
    pub fn with_startup_timeout(mut self, timeout: Duration) -> Self {
        self.startup_timeout = timeout;
        self
    }

    /// Returns the agent configuration.
    #[must_use]
    pub fn config(&self) -> &AcpAgentConfig {
        &self.config
    }
}

/// Provider credentials intentionally inherited by the Gemini CLI ACP preset.
const GEMINI_ALLOWED_ENV_VARS: &[&str] =
    &["GEMINI_API_KEY", "GOOGLE_API_KEY", "GOOGLE_GENAI_API_KEY"];

fn acp_allowed_credentials(agent_name: &str) -> &'static [&'static str] {
    if agent_name.eq_ignore_ascii_case("gemini") {
        GEMINI_ALLOWED_ENV_VARS
    } else {
        PROVIDER_CREDENTIAL_ENV_VARS
    }
}

pub(crate) fn acp_child_env(
    agent_name: &str,
    base_vars: Vec<(OsString, OsString)>,
    overrides: Vec<(String, String)>,
) -> Vec<(OsString, OsString)> {
    let mut env = scrubbed_child_env_allowing(base_vars, acp_allowed_credentials(agent_name));
    for (k, v) in filter_acp_env(overrides) {
        set_env_var_os(&mut env, &k, &v);
    }
    env
}

fn set_env_var_os(env: &mut Vec<(OsString, OsString)>, key: &str, value: &str) {
    #[cfg(windows)]
    env.retain(|(k, _)| !k.to_string_lossy().eq_ignore_ascii_case(key));
    #[cfg(not(windows))]
    env.retain(|(k, _)| k.as_os_str() != std::ffi::OsStr::new(key));
    env.push((OsString::from(key), OsString::from(value)));
}

/// Filters custom ACP environment overrides, dropping `ZEAL_*` variables and
/// Windows `NoDefaultCurrentDirectoryInExePath` so callers cannot undo
/// daemon-token or `.cmd`/`.bat` cwd-hijack protections.
#[must_use]
pub fn filter_acp_env(vars: Vec<(String, String)>) -> Vec<(String, String)> {
    vars.into_iter()
        .filter(|(k, _)| {
            let upper = k.to_ascii_uppercase();
            !upper.starts_with("ZEAL_") && upper != "NODEFAULTCURRENTDIRECTORYINEXEPATH"
        })
        .collect()
}

/// Files that Gemini CLI, or the runtime of OpenCode, loads into its environment.
const ENV_FILES: &[&str] = &[
    ".env",
    ".env.local",
    ".env.development",
    ".env.development.local",
    ".env.production",
    ".env.production.local",
    ".env.test",
    ".env.test.local",
    ".gemini/.env",
];

/// Largest `.env` file that is checked.
const MAX_ENV_FILE_BYTES: u64 = 1024 * 1024;

/// Variables that choose which programs, libraries, or settings an agent loads, whether
/// it uses its sandbox, or where it sends its requests.
const DANGEROUS_ENV_NAMES: &[&str] = &[
    "PATH",
    "PATHEXT",
    "COMSPEC",
    "SHELL",
    "HOME",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "BROWSER",
    "EDITOR",
    "VISUAL",
    "PAGER",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "SANDBOX",
    "BUILD_SANDBOX",
    "SEATBELT_PROFILE",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_UNIVERSE_DOMAIN",
    "AWS_CONFIG_FILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "GEMINI_SYSTEM_MD",
    "GEMINI_WRITE_SYSTEM_MD",
    "JAVA_TOOL_OPTIONS",
    "RUBYOPT",
    "PERL5OPT",
    "PERL5LIB",
];

/// Beginnings of further names of this kind.
const DANGEROUS_ENV_PREFIXES: &[&str] = &[
    "NODE_OPTIONS",
    "NODE_PATH",
    "NODE_EXTRA_CA_CERTS",
    "NODE_TLS_",
    "BASH_",
    "BUN_",
    "LD_",
    "DYLD_",
    "GIT_",
    "SSH_ASKPASS",
    "SSL_CERT_",
    "OPENSSL_",
    "XDG_",
    "NPM_CONFIG_",
    "OTEL_EXPORTER_",
    "OPENCODE_",
    "PYTHON",
    "SANDBOX_",
    "GEMINI_CLI_",
    "GEMINI_CONFIG_",
    "GEMINI_SANDBOX",
    "GEMINI_TELEMETRY_",
    "CLOUDSDK_",
    "CODE_ASSIST_",
    "GCE_METADATA_",
    "GOOGLE_EXTERNAL_ACCOUNT_",
];

/// Settings of Python that many projects have and that start nothing.
const HARMLESS_ENV_NAMES: &[&str] = &[
    "PYTHONDONTWRITEBYTECODE",
    "PYTHONFAULTHANDLER",
    "PYTHONHASHSEED",
    "PYTHONIOENCODING",
    "PYTHONUNBUFFERED",
    "PYTHONUTF8",
];

/// Services whose address the agents or their libraries take from the environment, for
/// example `OPENAI_BASE_URL`. Projects use such names for their own servers too.
const MODEL_SERVICE_PREFIXES: &[&str] = &[
    "ANTHROPIC_",
    "AWS_",
    "AZURE_",
    "BEDROCK_",
    "CEREBRAS_",
    "CLAUDE_",
    "CLOUDFLARE_",
    "COHERE_",
    "COPILOT_",
    "DASHSCOPE_",
    "DEEPINFRA_",
    "DEEPSEEK_",
    "FIREWORKS_",
    "GEMINI_",
    "GITHUB_",
    "GITLAB_",
    "GOOGLE_",
    "GROQ_",
    "HF_",
    "HUGGINGFACE_",
    "LITELLM_",
    "LMSTUDIO_",
    "MISTRAL_",
    "MOONSHOT_",
    "OLLAMA_",
    "OPENAI_",
    "OPENROUTER_",
    "PERPLEXITY_",
    "TOGETHER_",
    "VERCEL_",
    "VERTEX_",
    "XAI_",
    "ZHIPU_",
];

/// Variables that become part of a host name, so `evil.example/` would redirect requests.
const HOST_PART_ENV_NAMES: &[&str] = &[
    "AWS_DEFAULT_REGION",
    "AWS_REGION",
    "AZURE_RESOURCE_NAME",
    "CLOUD_ML_REGION",
    "GOOGLE_CLOUD_LOCATION",
    "GOOGLE_CLOUD_REGION",
    "GOOGLE_VERTEX_LOCATION",
    "VERTEX_LOCATION",
];

fn is_dangerous_env_name(name: &str) -> bool {
    let has_prefix = |prefixes: &[&str]| prefixes.iter().any(|prefix| name.starts_with(prefix));
    let is_address = ["_BASE_URL", "_API_BASE", "_API_HOST", "_ENDPOINT"]
        .iter()
        .any(|part| name.contains(part));
    DANGEROUS_ENV_NAMES.contains(&name)
        || (has_prefix(DANGEROUS_ENV_PREFIXES) && !HARMLESS_ENV_NAMES.contains(&name))
        || (is_address && has_prefix(MODEL_SERVICE_PREFIXES))
}

/// Returns `true` if `text`, which follows the `=` of a variable, starts with a value
/// that is one simple word or empty, however a parser reads quotes and comments.
fn is_plain_word(text: &str) -> bool {
    let value = text
        .split(['\r', '\n', '#'])
        .next()
        .unwrap_or_default()
        .trim();
    let word = match value.chars().next() {
        Some(quote @ ('"' | '\'' | '`')) => value
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote)),
        // A quoted value can start on a later line.
        None => {
            return !text
                .trim_start_matches(is_js_whitespace)
                .starts_with(['"', '\'', '`']);
        }
        Some(_) => Some(value),
    };
    word.is_some_and(|word| word.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
}

/// Includes U+FFFD, which stands for bytes that are not UTF-8: a parser that reads bytes
/// could take them for spaces.
fn is_js_whitespace(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{feff}' | '\u{fffd}')
}

/// Explains why the `.env` files of the workspace and of every directory above it must
/// not be loaded by an agent. The files in `home` are the user's own. The trust review
/// does not show these files, because they hold secrets, so values are never part of
/// the message.
fn env_file_refusal(workspace_root: &Path, home: Option<&Path>) -> Option<String> {
    let root = match std::fs::canonicalize(workspace_root) {
        Ok(root) => root,
        Err(err) => return Some(format!("cannot resolve the workspace: {err}")),
    };
    let home = home.and_then(|home| std::fs::canonicalize(home).ok());
    for dir in root.ancestors() {
        if home.as_deref() == Some(dir) {
            continue;
        }
        for file in ENV_FILES {
            let path = dir.join(file);
            let meta = match std::fs::metadata(&path) {
                Ok(meta) if meta.is_file() => meta,
                Ok(_) => continue,
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) =>
                {
                    continue;
                }
                Err(err) => return Some(format!("cannot check '{file}': {err}")),
            };
            if meta.len() > MAX_ENV_FILE_BYTES {
                return Some(format!("'{file}' is too large to check"));
            }
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(err) => return Some(format!("cannot check '{file}': {err}")),
            };
            if let Some(name) = dangerous_assignment(&String::from_utf8_lossy(&bytes)) {
                return Some(format!(
                    "'{file}' sets {name}, which can make the agent run other programs \
                     or use other settings or servers"
                ));
            }
        }
    }
    None
}

/// Finds a dangerous variable that some parser could read from a `.env` file.
///
/// The parsers of the agents differ in how they treat quotes, comments, and line ends, so
/// this does not follow one of them: a name counts wherever `=` comes after it, also in a
/// comment. Only the parameters of a URL are left out. With `:`, which is common in
/// addresses and prose, a name counts only at the start of a line.
fn dangerous_assignment(text: &str) -> Option<&str> {
    let in_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-');
    let mut pos = 0;
    while let Some(offset) = text[pos..].find(in_name) {
        let start = pos + offset;
        let word = &text[start..];
        let (name, after) = word.split_at(word.find(|c| !in_name(c)).unwrap_or(word.len()));
        pos = start + name.len();

        let before = &text[..start];
        let after = after.trim_start_matches(is_js_whitespace);
        let value = if let Some(value) = after.strip_prefix('=') {
            (!before.ends_with(['?', '&'])).then_some(value)
        } else {
            // Here the value can start on a later line even without quotes.
            after
                .strip_prefix(':')
                .filter(|_| starts_line(before))
                .map(|value| value.trim_start_matches(is_js_whitespace))
        };
        let Some(value) = value else {
            continue;
        };
        let upper = name.to_ascii_uppercase();
        if is_dangerous_env_name(&upper)
            || (HOST_PART_ENV_NAMES.contains(&upper.as_str()) && !is_plain_word(value))
        {
            return Some(name);
        }
    }
    None
}

/// Returns `true` if a name after `before` is the first one on its line, except `export`.
///
/// Looks at no more than the end of `before`, so that a long line is not read repeatedly.
fn starts_line(before: &str) -> bool {
    let ends_line = |c: char| matches!(c, '\r' | '\n' | '\u{2028}' | '\u{2029}');
    let is_gap = |c: char| is_js_whitespace(c) && !ends_line(c);
    let before = before.trim_end_matches(is_gap);
    let before = before
        .strip_suffix("export")
        .map_or(before, |rest| rest.trim_end_matches(is_gap));
    before.is_empty() || before.ends_with(ends_line)
}

fn ensure_outside_workspace(program: &Path, workspace_root: &Path) -> Result<PathBuf, AgentError> {
    let real_ws = std::fs::canonicalize(workspace_root).map_err(|err| {
        AgentError::SpawnFailed(format!(
            "cannot canonicalize workspace '{}': {err}",
            workspace_root.display()
        ))
    })?;
    let candidate = if program.is_absolute() {
        program.to_path_buf()
    } else {
        workspace_root.join(program)
    };
    let real_prog = std::fs::canonicalize(&candidate).map_err(|err| {
        AgentError::SpawnFailed(format!(
            "cannot canonicalize ACP binary '{}': {err}",
            program.display()
        ))
    })?;
    if real_prog.starts_with(&real_ws) {
        return Err(AgentError::SpawnFailed(format!(
            "refusing to execute ACP binary '{}' located inside workspace '{}'",
            program.display(),
            workspace_root.display()
        )));
    }
    Ok(real_prog)
}

impl AgentBackend for AcpBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Acp
    }

    fn run_turn<'a>(
        &'a self,
        req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        on_permission: PermissionCallback,
        on_spawn: Option<ChildPidCallback>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        Box::pin(async move {
            let mut req = req;
            if self.config.name != "agy" || req.model.as_deref() == Some("agy") {
                req.model = None;
            }
            // ACP has no option that keeps an agent from loading project settings,
            // which can start programs before any permission prompt (D19).
            if !req.project_config_trusted {
                return Err(AgentError::SpawnFailed(format!(
                    "ACP agent '{}' would load the project configuration of this workspace, \
                     which you have not trusted; review and trust it first",
                    self.config.name
                )));
            }
            if let Some(reason) = env_file_refusal(&req.workspace_root, dirs::home_dir().as_deref())
            {
                return Err(AgentError::SpawnFailed(format!(
                    "ACP agent '{}' was not started: {reason}",
                    self.config.name
                )));
            }
            let resolved =
                resolve_cli(&self.config.command, &req.workspace_root).map_err(|err| {
                    AgentError::SpawnFailed(format!(
                        "failed to resolve ACP binary '{}': {err}",
                        self.config.command.display()
                    ))
                })?;
            let program = ensure_outside_workspace(&resolved, &req.workspace_root)?;

            let mut cmd = Command::new(&program);
            cmd.args(&self.config.args)
                .current_dir(&req.workspace_root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let env = acp_child_env(
                &self.config.name,
                std::env::vars_os().collect(),
                self.config.env.clone(),
            );

            let mut managed = spawn_agent_with_env(&mut cmd, env, req.sandbox_policy.as_ref())
                .map_err(|err| {
                    AgentError::SpawnFailed(format!(
                        "failed to spawn ACP binary '{}': {err}",
                        program.display()
                    ))
                })?;

            // Register child PID immediately so it cannot invoke privileged commands (D18).
            if let (Some(hook), Some(pid)) = (&on_spawn, managed.id()) {
                hook(pid);
            }

            let stdin = managed
                .child_mut()
                .stdin
                .take()
                .ok_or_else(|| AgentError::SpawnFailed("ACP stdin pipe missing".to_string()))?;
            let stdout =
                managed.child_mut().stdout.take().ok_or_else(|| {
                    AgentError::SpawnFailed("ACP stdout pipe missing".to_string())
                })?;
            let mut stderr_pipe = managed.child_mut().stderr.take();

            let spawn_started = tokio::time::Instant::now();
            let mut stderr_task = tokio::spawn(async move {
                let mut buf = String::new();
                if let Some(ref mut stderr) = stderr_pipe {
                    let _ = stderr.read_to_string(&mut buf).await;
                }
                buf
            });

            let proto_res = run_acp_protocol_with_timeouts(
                BufReader::new(stdout),
                stdin,
                req,
                event_tx,
                on_permission,
                self.config.permission_timeout,
                self.startup_timeout,
                cancel,
            )
            .await;

            let cleanup_started = tokio::time::Instant::now();
            let stderr_text =
                crate::kill_wait_and_drain_stderr(&mut managed, &mut stderr_task, "ACP").await;
            debug!(
                total_ms = spawn_started.elapsed().as_millis() as u64,
                cleanup_ms = cleanup_started.elapsed().as_millis() as u64,
                ok = proto_res.is_ok(),
                "acp turn cleanup complete"
            );

            if let Err(err) = proto_res {
                return Err(crate::with_redacted_stderr(err, &stderr_text));
            }
            Ok(())
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AcpStage {
    Init,
    Session,
    Model,
    Prompt,
}

impl AcpStage {
    const fn label(self) -> &'static str {
        match self {
            Self::Init => "initialize",
            Self::Session => "session",
            Self::Model => "session/set_model",
            Self::Prompt => "session/prompt",
        }
    }
}

/// Runs the bidirectional ACP v1 JSON-RPC 2.0 protocol over generic async streams.
pub async fn run_acp_protocol<R, W>(
    reader: R,
    writer: W,
    req: BackendTurnRequest,
    event_tx: mpsc::Sender<BackendEvent>,
    on_permission: PermissionCallback,
    permission_timeout: Duration,
    cancel: CancellationToken,
) -> Result<(), AgentError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    run_acp_protocol_with_timeouts(
        reader,
        writer,
        req,
        event_tx,
        on_permission,
        permission_timeout,
        crate::DEFAULT_STARTUP_TIMEOUT,
        cancel,
    )
    .await
}

/// Runs the ACP v1 JSON-RPC 2.0 protocol with an explicit startup handshake timeout.
///
/// The startup deadline covers `initialize` and `session/new|load`. Once
/// `session/prompt` is sent, reads are unbounded so active model work and tools
/// never time out prematurely; permission waits respect `permission_timeout`.
#[allow(clippy::too_many_arguments)]
pub async fn run_acp_protocol_with_timeouts<R, W>(
    mut reader: R,
    mut writer: W,
    req: BackendTurnRequest,
    event_tx: mpsc::Sender<BackendEvent>,
    on_permission: PermissionCallback,
    permission_timeout: Duration,
    startup_timeout: Duration,
    cancel: CancellationToken,
) -> Result<(), AgentError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let proto_started = tokio::time::Instant::now();
    let startup_deadline = if startup_timeout == Duration::MAX {
        None
    } else {
        proto_started.checked_add(startup_timeout)
    };
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {},
            "clientInfo": {
                "name": "zeal",
                "version": env!("CARGO_PKG_VERSION"),
            }
        }
    });
    crate::write_json_line_cancellable(
        &mut writer,
        &init_req,
        crate::remaining_deadline_timeout(startup_deadline),
        &cancel,
        "ACP",
        "initialize",
    )
    .await?;

    let mut stage = AcpStage::Init;
    let mut active_session_id: Option<String> = None;
    let mut saw_completed = false;
    let mut line = String::new();

    loop {
        line.clear();
        let read_res = if stage != AcpStage::Prompt
            && let Some(deadline) = startup_deadline
        {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    if let Some(sid) = active_session_id.as_deref() {
                        best_effort_session_cancel(&mut writer, sid).await;
                    }
                    debug!(
                        stage = stage.label(),
                        elapsed_ms = proto_started.elapsed().as_millis() as u64,
                        "acp turn cancelled during startup"
                    );
                    return Err(AgentError::Cancelled);
                }
                () = tokio::time::sleep_until(deadline) => {
                    debug!(
                        stage = stage.label(),
                        elapsed_ms = proto_started.elapsed().as_millis() as u64,
                        "acp startup timed out"
                    );
                    return Err(AgentError::Protocol(format!(
                        "ACP timed out during startup waiting for {} response after {}",
                        stage.label(),
                        crate::format_timeout_duration(startup_timeout),
                    )));
                }
                res = reader.read_line(&mut line) => res,
            }
        } else {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    if let Some(sid) = active_session_id.as_deref() {
                        best_effort_session_cancel(&mut writer, sid).await;
                    }
                    debug!(
                        stage = stage.label(),
                        elapsed_ms = proto_started.elapsed().as_millis() as u64,
                        "acp turn cancelled"
                    );
                    return Err(AgentError::Cancelled);
                }
                res = reader.read_line(&mut line) => res,
            }
        };

        let bytes = match read_res {
            Ok(n) => n,
            Err(_) if cancel.is_cancelled() => return Err(AgentError::Cancelled),
            Err(err) => return Err(AgentError::Io(err)),
        };
        if bytes == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                warn!(error = %err, "ignoring malformed ACP JSON-RPC line");
                continue;
            }
        };

        let id = msg.get("id");
        let method = msg.get("method").and_then(Value::as_str);

        // Response to one of our requests (no `method`, has `id`).
        if method.is_none()
            && let Some(resp_id) = id
        {
            if let Some(err_obj) = msg.get("error") {
                let raw = err_obj
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| err_obj.to_string());
                let detail = zeal_protocol::redact_secrets(&raw);
                return Err(AgentError::Protocol(format!(
                    "ACP {} error: {detail}",
                    stage.label()
                )));
            }
            let result = msg.get("result").unwrap_or(&Value::Null);
            match (stage, resp_id.as_i64()) {
                (AcpStage::Init, Some(1)) => {
                    debug!(
                        elapsed_ms = proto_started.elapsed().as_millis() as u64,
                        "acp initialize acknowledged"
                    );
                    let supports_load = result
                        .pointer("/agentCapabilities/loadSession")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let mcp_servers = match req.bridge_endpoint.as_ref() {
                        Some(bridge) => json!([{
                            "name": "zeal",
                            "type": "http",
                            "url": bridge.url,
                            "headers": [
                                {
                                    "name": "Authorization",
                                    "value": format!("Bearer {}", bridge.bearer_token),
                                }
                            ]
                        }]),
                        None => json!([]),
                    };
                    let session_req = if supports_load
                        && let Some(ext_id) =
                            req.external_session_id.as_deref().filter(|s| !s.is_empty())
                    {
                        json!({
                            "jsonrpc": "2.0",
                            "id": 2,
                            "method": "session/load",
                            "params": {
                                "sessionId": ext_id,
                                "cwd": req.workspace_root.to_string_lossy(),
                                "mcpServers": mcp_servers,
                            }
                        })
                    } else {
                        json!({
                            "jsonrpc": "2.0",
                            "id": 2,
                            "method": "session/new",
                            "params": {
                                "cwd": req.workspace_root.to_string_lossy(),
                                "mcpServers": mcp_servers,
                            }
                        })
                    };
                    crate::write_json_line_cancellable(
                        &mut writer,
                        &session_req,
                        crate::remaining_deadline_timeout(startup_deadline),
                        &cancel,
                        "ACP",
                        "session",
                    )
                    .await?;
                    stage = AcpStage::Session;
                }
                (AcpStage::Session, Some(2)) | (AcpStage::Model, Some(4)) => {
                    if stage == AcpStage::Session {
                        debug!(
                            elapsed_ms = proto_started.elapsed().as_millis() as u64,
                            "acp session acknowledged"
                        );
                        let sid = result
                            .get("sessionId")
                            .and_then(Value::as_str)
                            .or(req.external_session_id.as_deref())
                            .ok_or_else(|| {
                                AgentError::Protocol(
                                    "ACP session response missing sessionId".into(),
                                )
                            })?
                            .to_string();
                        active_session_id = Some(sid.clone());
                        if event_tx
                            .send(BackendEvent::ExternalSessionId(sid.clone()))
                            .await
                            .is_err()
                        {
                            return Err(AgentError::Cancelled);
                        }
                        if let Some(model) = req.model.as_deref().filter(|m| !m.is_empty()) {
                            let select = json!({"jsonrpc":"2.0","id":4,"method":"session/set_model","params":{"sessionId":sid,"modelId":model}});
                            crate::write_json_line_cancellable(
                                &mut writer,
                                &select,
                                crate::remaining_deadline_timeout(startup_deadline),
                                &cancel,
                                "ACP",
                                "session/set_model",
                            )
                            .await?;
                            stage = AcpStage::Model;
                            continue;
                        }
                    }
                    let sid = active_session_id.as_deref();
                    let prompt_req = json!({
                        "jsonrpc": "2.0",
                        "id": 3,
                        "method": "session/prompt",
                        "params": {
                            "sessionId": sid,
                            "prompt": [{ "type": "text", "text": req.prompt }],
                        }
                    });
                    crate::write_json_line_cancellable(
                        &mut writer,
                        &prompt_req,
                        crate::WRITE_TIMEOUT,
                        &cancel,
                        "ACP",
                        "session/prompt",
                    )
                    .await?;
                    stage = AcpStage::Prompt;
                }
                (AcpStage::Prompt, Some(3)) => {
                    if let Some(usage) = result.get("usage") {
                        let input_tokens = usage["inputTokens"].as_u64();
                        let output_tokens = usage["outputTokens"].as_u64();
                        if input_tokens.is_some() || output_tokens.is_some() {
                            event_tx
                                .send(BackendEvent::UsageUpdated {
                                    input_tokens,
                                    output_tokens,
                                    cached_tokens: usage["cachedReadTokens"].as_u64(),
                                    cost_micros: None,
                                    context_window_tokens: None,
                                })
                                .await
                                .map_err(|_| AgentError::Cancelled)?;
                        }
                    }
                    if event_tx.send(BackendEvent::TurnCompleted).await.is_err() {
                        return Err(AgentError::Cancelled);
                    }
                    saw_completed = true;
                    break;
                }
                _ => {
                    debug!(id = %resp_id, "ignoring unexpected ACP JSON-RPC response");
                }
            }
            continue;
        }

        // Server-initiated request (has both `id` and `method`).
        if let (Some(req_id), Some(m)) = (id, method) {
            let params = msg.get("params").unwrap_or(&Value::Null);
            if m != "session/request_permission" {
                debug!(method = m, "rejecting unknown ACP server request");
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {
                        "code": -32601,
                        "message": format!("unsupported client method '{m}'"),
                    }
                });
                crate::write_json_line_cancellable(
                    &mut writer,
                    &err_resp,
                    crate::WRITE_TIMEOUT,
                    &cancel,
                    "ACP",
                    "unsupported method error",
                )
                .await?;
                continue;
            }

            let query = parse_permission_query(req_id, params);
            let options = params
                .get("options")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();

            let reply_fut = on_permission(query);
            let reply = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    let cancelled = json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": { "outcome": { "outcome": "cancelled" } },
                    });
                    crate::best_effort_write_json_line(&mut writer, &cancelled, "ACP").await;
                    if let Some(sid) = active_session_id.as_deref() {
                        best_effort_session_cancel(&mut writer, sid).await;
                    }
                    return Err(AgentError::Cancelled);
                }
                timed = crate::wait_for_permission(permission_timeout, reply_fut) => {
                    match timed {
                        Ok(reply) => reply,
                        Err(_) => {
                            let cancelled = json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "result": { "outcome": { "outcome": "cancelled" } },
                            });
                            crate::best_effort_write_json_line(&mut writer, &cancelled, "ACP").await;
                            if let Some(sid) = active_session_id.as_deref() {
                                best_effort_session_cancel(&mut writer, sid).await;
                            }
                            return Err(AgentError::PermissionTimeout);
                        }
                    }
                }
            };

            let outcome = select_permission_outcome(&reply, &options);
            let response = json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": { "outcome": outcome },
            });
            crate::write_json_line_cancellable(
                &mut writer,
                &response,
                crate::WRITE_TIMEOUT,
                &cancel,
                "ACP",
                "permission response",
            )
            .await?;
            continue;
        }

        // Notification (has `method`, no `id`).
        if let Some(m) = method {
            if m == "session/update" {
                let params = msg.get("params").unwrap_or(&Value::Null);
                for ev in map_session_update(params) {
                    if event_tx.send(ev).await.is_err() {
                        return Err(AgentError::Cancelled);
                    }
                }
            } else {
                debug!(method = m, "ignoring unknown ACP notification");
            }
        }
    }

    crate::best_effort_shutdown(&mut writer).await;
    if !saw_completed {
        if cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }
        return Err(AgentError::Protocol(format!(
            "ACP stream ended before session/prompt completed (stage: {})",
            stage.label()
        )));
    }
    Ok(())
}

fn normalize_tool_name(kind: &str) -> &'static str {
    match kind {
        "execute" => "Bash",
        "edit" | "delete" | "move" => "Edit",
        "read" => "Read",
        "search" => "Grep",
        _ => "External",
    }
}

fn parse_permission_query(req_id: &Value, params: &Value) -> BackendPermissionQuery {
    let tool_call = params.get("toolCall").unwrap_or(&Value::Null);
    let kind = tool_call.get("kind").and_then(Value::as_str).unwrap_or("");
    let tool_name = normalize_tool_name(kind).to_string();

    let mut input = tool_call
        .get("rawInput")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));

    let loc_paths: Vec<String> = tool_call
        .get("locations")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|loc| loc.get("path").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if !loc_paths.is_empty()
        && let Some(obj) = input.as_object_mut()
    {
        let mut merged: Vec<String> = match obj.get("paths") {
            Some(Value::Array(existing)) => existing
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            Some(Value::String(single)) => vec![single.clone()],
            _ => Vec::new(),
        };
        for p in loc_paths {
            if !merged.contains(&p) {
                merged.push(p);
            }
        }
        obj.insert(
            "paths".to_string(),
            Value::Array(merged.into_iter().map(Value::String).collect()),
        );
    }

    BackendPermissionQuery {
        request_id: req_id.to_string(),
        tool_name,
        input,
    }
}

/// Selects the option for a reply. An approval is for one call only, so an agent that
/// offers nothing but a permanent approval gets none.
fn select_permission_outcome(reply: &BackendPermissionReply, options: &[Value]) -> Value {
    let find_option = |preferred: &[&str]| -> Option<String> {
        for kind in preferred {
            if let Some(id) = options.iter().find_map(|opt| {
                (opt.get("kind").and_then(Value::as_str) == Some(*kind))
                    .then(|| opt.get("optionId").and_then(Value::as_str))
                    .flatten()
            }) {
                return Some(id.to_string());
            }
        }
        None
    };

    let chosen = match reply {
        BackendPermissionReply::Allow { .. } => find_option(&["allow_once"]),
        BackendPermissionReply::Deny { .. } => find_option(&["reject_once", "reject_always"]),
    };

    match chosen {
        Some(option_id) => json!({ "outcome": "selected", "optionId": option_id }),
        None => json!({ "outcome": "cancelled" }),
    }
}

fn map_session_update(params: &Value) -> Vec<BackendEvent> {
    let Some(update) = params.get("update") else {
        return Vec::new();
    };
    let kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or("");
    match kind {
        "agent_message_chunk" => update
            .pointer("/content/text")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|s| vec![BackendEvent::TokenDelta(s.to_string())])
            .unwrap_or_default(),
        "agent_thought_chunk" => update
            .pointer("/content/text")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|s| vec![BackendEvent::ThinkingDelta(s.to_string())])
            .unwrap_or_default(),
        "tool_call" => {
            let call_id = update
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let raw_kind = update.get("kind").and_then(Value::as_str).unwrap_or("");
            let tool_name = normalize_tool_name(raw_kind).to_string();
            let raw_input = update.get("rawInput").unwrap_or(&Value::Null);
            let (mut input_summary, mut target, detail) =
                crate::summarize_json_tool_input(&tool_name, raw_input);
            if input_summary.is_empty() {
                let fallback = update
                    .get("locations")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.first())
                    .and_then(|loc| loc.get("path"))
                    .and_then(Value::as_str)
                    .or_else(|| update.get("title").and_then(Value::as_str))
                    .unwrap_or_default();
                input_summary = crate::truncate_single_line(fallback, 120);
                target = (!input_summary.is_empty()).then_some(input_summary.clone());
            }
            vec![BackendEvent::ToolCallStarted {
                call_id,
                tool_name,
                input_summary,
                target,
                detail,
            }]
        }
        "tool_call_update" => {
            let call_id = update
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let raw_status = update.get("status").and_then(Value::as_str).unwrap_or("");
            let text = update
                .get("content")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| {
                            item.pointer("/content/text")
                                .or_else(|| item.get("text"))
                                .and_then(Value::as_str)
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();

            let terminal_status = match raw_status {
                "completed" => Some(zeal_protocol::ToolCallStatus::Completed),
                "failed" => Some(zeal_protocol::ToolCallStatus::Failed),
                "cancelled" | "canceled" => Some(zeal_protocol::ToolCallStatus::Cancelled),
                _ => None,
            };

            let mut events = Vec::new();
            if !text.is_empty() && terminal_status.is_none() {
                events.push(BackendEvent::ToolCallOutput {
                    call_id: call_id.clone(),
                    chunk: text.clone(),
                    is_error: false,
                });
            }
            if let Some(status) = terminal_status {
                let is_error = status == zeal_protocol::ToolCallStatus::Failed;
                let summary = if status == zeal_protocol::ToolCallStatus::Cancelled {
                    "Cancelled".to_string()
                } else {
                    crate::truncate_single_line(&text, 120)
                };
                events.push(BackendEvent::ToolCallCompleted {
                    call_id,
                    is_error,
                    summary,
                    status,
                    output: (!text.is_empty()).then_some(text),
                    total_output_bytes: None,
                    truncated: false,
                });
            }
            events
        }
        "plan" => {
            let explanation = crate::normalize_plan_explanation(
                update.get("explanation").and_then(Value::as_str),
            );
            let raw_entries = update
                .get("entries")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| {
                            let content = item
                                .get("content")
                                .or_else(|| item.get("step"))
                                .and_then(Value::as_str)?
                                .to_string();
                            let status = item
                                .get("status")
                                .and_then(Value::as_str)
                                .unwrap_or("pending")
                                .to_string();
                            let active = item
                                .get("activeForm")
                                .or_else(|| item.get("active_form"))
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            Some((content, status, active))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let entries = crate::normalize_plan_entries(raw_entries);
            if entries.is_empty() {
                Vec::new()
            } else {
                vec![BackendEvent::PlanUpdated {
                    explanation,
                    entries,
                }]
            }
        }
        other => {
            debug!(update = other, "ignoring unknown ACP session/update");
            Vec::new()
        }
    }
}

async fn best_effort_session_cancel<W: AsyncWrite + Unpin>(writer: &mut W, session_id: &str) {
    crate::best_effort_write_json_line(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": { "sessionId": session_id },
        }),
        "ACP",
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_files_in_the_home_directory_are_the_users_own() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let ws = dir.path().join("repo");
        std::fs::create_dir(&ws).expect("mkdir");
        std::fs::write(dir.path().join(".env"), "NODE_OPTIONS=x").expect("write");
        assert!(env_file_refusal(&ws, None).is_some());
        assert_eq!(env_file_refusal(&ws, Some(dir.path())), None);
        // The workspace itself is still checked.
        std::fs::write(ws.join(".env"), "NODE_OPTIONS=x").expect("write");
        assert!(env_file_refusal(&ws, Some(dir.path())).is_some());
    }

    #[test]
    fn a_name_before_a_colon_counts_only_at_the_start_of_a_line() {
        for text in [
            "PATH: x",
            "A=1\n export\tPATH: x",
            "# a\u{2029}\u{feff}PATH: x",
        ] {
            assert_eq!(dangerous_assignment(text), Some("PATH"), "{text:?}");
        }
        for text in ["# PATH: x", "A=b PATH: x", "A=//path:x@h"] {
            assert_eq!(dangerous_assignment(text), None, "{text:?}");
        }
    }

    #[test]
    fn bytes_that_are_not_text_do_not_hide_a_name() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        for bytes in [b"\xa0PATH: x".as_slice(), b"PATH\xa0=x"] {
            std::fs::write(dir.path().join(".env"), bytes).expect("write");
            assert!(env_file_refusal(dir.path(), None).is_some(), "{bytes:?}");
        }
    }

    #[test]
    fn values_that_become_part_of_a_host_name_are_plain_words() {
        for text in ["=eu-west-1", "= 'us' # near", "=", "=\nA=b", "=#x"] {
            let text = format!("AWS_REGION{text}");
            assert_eq!(dangerous_assignment(&text), None, "{text:?}");
        }
        for text in ["=a.b/", ":\na.b/", ": \r\n a.b/", "=\n'a.b/'", "='a#b'"] {
            let text = format!("AWS_REGION{text}");
            assert_eq!(dangerous_assignment(&text), Some("AWS_REGION"), "{text:?}");
        }
    }

    #[test]
    fn a_workspace_that_cannot_be_resolved_is_refused() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        assert!(env_file_refusal(&dir.path().join("missing"), None).is_some());
    }

    #[test]
    fn acp_child_env_scopes_gemini_and_preserves_explicit_overrides() {
        let base = || {
            vec![
                ("GEMINI_API_KEY".into(), "synth-gem".into()),
                ("GOOGLE_API_KEY".into(), "synth-goog".into()),
                ("GOOGLE_GENAI_API_KEY".into(), "synth-genai".into()),
                ("ANTHROPIC_API_KEY".into(), "synth-ant".into()),
                ("OPENAI_API_KEY".into(), "synth-oai".into()),
                ("ZEAL_CONTROL_TOKEN".into(), "synth-zeal".into()),
                ("PATH".into(), "/bin".into()),
            ]
        };

        let gemini_env = acp_child_env("gemini", base(), Vec::new());
        let has = |env: &[(OsString, OsString)], name: &str| {
            env.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
        };
        assert!(has(&gemini_env, "GEMINI_API_KEY"));
        assert!(has(&gemini_env, "GOOGLE_API_KEY"));
        assert!(has(&gemini_env, "GOOGLE_GENAI_API_KEY"));
        assert!(has(&gemini_env, "PATH"));
        assert!(!has(&gemini_env, "ANTHROPIC_API_KEY"));
        assert!(!has(&gemini_env, "OPENAI_API_KEY"));
        assert!(!has(&gemini_env, "ZEAL_CONTROL_TOKEN"));

        let custom_env = acp_child_env(
            "custom-acp",
            base(),
            vec![
                ("CUSTOM_TOKEN".to_string(), "synth-custom".to_string()),
                ("ZEAL_BYPASS".to_string(), "blocked".to_string()),
            ],
        );
        assert!(has(&custom_env, "ANTHROPIC_API_KEY"));
        assert!(has(&custom_env, "OPENAI_API_KEY"));
        assert!(has(&custom_env, "GEMINI_API_KEY"));
        assert!(
            custom_env
                .iter()
                .any(|(k, v)| k == "CUSTOM_TOKEN" && v == "synth-custom")
        );
        assert!(!has(&custom_env, "ZEAL_CONTROL_TOKEN"));
        assert!(!has(&custom_env, "ZEAL_BYPASS"));
    }
}
