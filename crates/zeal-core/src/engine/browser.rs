//! The managed browser inside the engine: one place decides about every browser call of an
//! agent (Phase 5A §3.3), and the commands of the user drive the same pages.

use super::{
    CommandOutcome, CoreEngine, EngineShared, PendingPermission, TurnScope, blocking,
    persist_and_broadcast, record_audit,
};
use crate::CoreError;
use crate::bridge::AgentCapability;
use crate::config::{BrowserViewport, LiveConfig, SearchProvider, ZealConfig};
use crate::context::{Trust, frame};
use crate::hooks::{HookContext, HookSet, run_hook};
use crate::permissions::{
    BROWSER_TOOLS, BrokerVerdict, BrowserAccess, BrowserActionKind, PolicyOverlay, ToolActionKind,
    bridge_browser_tool, redact_secrets, storable_args,
};
use crate::questions;
use crate::store::{EventStore, PermissionAuditRecord, now_unix_secs};
use crate::trust::WorkspaceTrust;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeal_agents::{
    ChildPidCallback, ExternalToolDef, ExternalToolOutput, ExternalToolSet, ExternalTools,
    ToolImage,
};
use zeal_browser::BrowserError;
use zeal_browser::detect::detect;
use zeal_browser::manager::{BrowserManager, BrowserOptions, Launcher, PageAction, PageEvent};
use zeal_browser::url_policy::{PageUrl, display_url, parse_page_url};
use zeal_protocol::{
    AutonomyMode, BrowserInput, BrowserMouseKind, ClientCommand, EventEnvelope, HookStage,
    PermissionDecision, ServerEvent,
};
use zeal_sandbox::net_policy::{HostPattern, NetDefault};

/// Live page events that a slow client may miss.
pub(super) const EVENT_CAPACITY: usize = 32;
/// Commands of the user that may wait for one page.
const COMMAND_CAPACITY: usize = 64;
/// Longest time an agent behind the bridge waits for an answer.
pub(super) const BRIDGE_ASK_LIMIT: Duration = Duration::from_secs(300);
/// Longest time shutdown waits for the browsers to close.
const CLOSE_WAIT: Duration = Duration::from_secs(5);
/// Longest text that one call returns.
const MAX_RESULT_CHARS: usize = 60_000;
/// Longest search of the user.
const MAX_QUERY_CHARS: usize = 2048;

const NEEDS_INTERACTIVE: &str = "this needs approval in an interactive session";
const NOT_OPEN: &str = "no page is open; call browser_open first";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What the user asked a page to do.
pub(super) enum UserCommand {
    Navigate(PathBuf, PageUrl),
    /// Opens the start page, unless there is a page.
    OpenFirst(PathBuf, PageUrl),
    Input(BrowserInput),
    Watch(bool),
    Close,
}

fn is_move(command: &UserCommand) -> bool {
    matches!(
        command,
        UserCommand::Input(BrowserInput::Mouse {
            kind: BrowserMouseKind::Move,
            ..
        })
    )
}

/// The browsers of one engine.
pub(crate) struct BrowserService {
    manager: Arc<BrowserManager>,
    store: Arc<EventStore>,
    config: LiveConfig,
    bridge_port: OnceLock<u16>,
    events: broadcast::Sender<EventEnvelope>,
    /// Taken by the task that forwards page events, once there is a runtime.
    incoming: Mutex<Option<mpsc::Receiver<PageEvent>>>,
    /// Latest status of each session, for a client that missed events.
    statuses: Arc<Mutex<HashMap<String, EventEnvelope>>>,
    /// The waiting commands of the user per session, so that they keep their order. A
    /// session has an entry only while a task runs its commands.
    queues: Arc<Mutex<HashMap<String, VecDeque<UserCommand>>>>,
    stopped: Arc<AtomicBool>,
    /// How many clients watch each session.
    watchers: Mutex<HashMap<String, usize>>,
}

impl BrowserService {
    pub(super) fn new(
        state_dir: PathBuf,
        config: LiveConfig,
        launcher: Arc<dyn Launcher>,
        events: broadcast::Sender<EventEnvelope>,
        store: Arc<EventStore>,
    ) -> Self {
        let (page_events, incoming) = mpsc::channel(EVENT_CAPACITY);
        let browsers = state_dir.join("browser");
        std::thread::spawn(move || remove_dead_profiles(&browsers));
        // History that expired while Zeal did not run goes now, also when recording is off.
        let expiring = Arc::clone(&store);
        let days = config.current().browser.history_retention_days;
        std::thread::spawn(move || {
            if let Err(err) = expiring.expire_browser_history(days, now_unix_secs()) {
                tracing::warn!(error = %err, "old browsing history was not deleted");
            }
        });
        let service = Self {
            manager: BrowserManager::new(state_dir, launcher, page_events),
            store,
            config,
            bridge_port: OnceLock::new(),
            events,
            incoming: Mutex::new(Some(incoming)),
            statuses: Arc::default(),
            queues: Arc::default(),
            stopped: Arc::default(),
            watchers: Mutex::default(),
        };
        service.refresh();
        service
    }

    /// Passes the current settings to the browsers. The lists and the zoom apply at once.
    pub(super) fn refresh(&self) {
        let config = self.config.current();
        let NetworkLists {
            allowed,
            approved,
            blocked,
            default,
        } = network_lists(&config);
        self.manager.set_options(BrowserOptions {
            executable: config.browser.executable.clone(),
            mobile: config.browser.viewport == BrowserViewport::Mobile,
            headless: config.browser.headless,
            ephemeral: config.browser.ephemeral_profile,
            attach_errors: config.browser.attach_errors,
            zoom_percent: config.browser.zoom_percent,
            allowed,
            approved,
            blocked,
            default,
            internal_deny: self.bridge_port.get().copied().into_iter().collect(),
        });
    }

    /// No page may reach the Internal MCP Bridge.
    pub(super) fn set_bridge_port(&self, port: u16) {
        let _ = self.bridge_port.set(port);
        self.refresh();
    }

    /// Why agents cannot use the browser, if they cannot.
    pub(super) fn unavailable(&self) -> Option<&'static str> {
        unavailable(&self.config.current())
    }

    /// Shows `reason` in the browser pane of `session`, in the phase its page has.
    fn notice(&self, session: &str, reason: &str) {
        self.start();
        self.manager.notice(session, Some(reason.to_string()));
    }

    pub(super) fn latest_status(&self, session: &str) -> Option<EventEnvelope> {
        lock(&self.statuses).get(session).cloned()
    }

    /// Starts forwarding page events. Does nothing outside of a runtime.
    pub(super) fn start(&self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let Some(mut incoming) = lock(&self.incoming).take() else {
            return;
        };
        let events = self.events.clone();
        let statuses = Arc::clone(&self.statuses);
        let store = Arc::clone(&self.store);
        let config = self.config.clone();
        runtime.spawn(async move {
            while let Some(event) = incoming.recv().await {
                if let PageEvent::Visit {
                    workspace,
                    url,
                    title,
                } = event
                {
                    record_visit(&store, &config, workspace, url, title).await;
                    continue;
                }
                let is_status = matches!(event, PageEvent::Status { .. });
                let Some(envelope) = envelope(event) else {
                    continue;
                };
                if is_status {
                    lock(&statuses).insert(envelope.session_id.clone(), envelope.clone());
                }
                let _ = events.send(envelope);
            }
        });
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// Closes every browser, within the time limit.
    pub(super) async fn shutdown(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        lock(&self.queues).clear();
        if tokio::time::timeout(CLOSE_WAIT, self.manager.close_all())
            .await
            .is_err()
        {
            tracing::warn!("the browsers did not close in time");
        }
    }

    /// Queues `command` behind the other commands of the user for this session. Returns
    /// `false` if too many are waiting.
    ///
    /// Closing does not wait for a page that is loading: the load is given up, and so are
    /// the addresses and input that still wait for the page.
    pub(super) fn queue(&self, session: &str, command: UserCommand) -> bool {
        self.start();
        let mut queues = lock(&self.queues);
        let close = matches!(command, UserCommand::Close);
        if let Some(waiting) = queues.get_mut(session) {
            if close {
                waiting.retain(|command| matches!(command, UserCommand::Watch(_)));
            }
            // Only the last position counts. Moves over a loading page would fill the queue,
            // and the click after them would be lost.
            if is_move(&command) && waiting.back().is_some_and(is_move) {
                waiting.pop_back();
            }
            if waiting.len() >= COMMAND_CAPACITY {
                return false;
            }
        }
        if close {
            self.manager.request_close(session);
        }
        if let Some(waiting) = queues.get_mut(session) {
            waiting.push_back(command);
            return true;
        }
        queues.insert(session.to_string(), VecDeque::from([command]));
        let manager = Arc::clone(&self.manager);
        let waiting = Arc::clone(&self.queues);
        let stopped = Arc::clone(&self.stopped);
        let session = session.to_string();
        tokio::spawn(async move {
            loop {
                // The ticket is taken under the lock, so a later close counts for it.
                let (command, ticket) = {
                    let mut waiting = lock(&waiting);
                    if stopped.load(Ordering::SeqCst) {
                        return;
                    }
                    let Some(command) = waiting.get_mut(&session).and_then(VecDeque::pop_front)
                    else {
                        waiting.remove(&session);
                        return;
                    };
                    (command, manager.ticket(&session))
                };
                run_user_command(&manager, &session, command, ticket).await;
            }
        });
        true
    }

    /// Like [`Self::queue`] for a caller that may run while the runtime ends.
    fn queue_if_running(&self, session: &str, command: UserCommand) {
        if tokio::runtime::Handle::try_current().is_ok() {
            self.queue(session, command);
        }
    }

    pub(super) fn has_user_control(&self, session: &str) -> bool {
        self.manager.has_user_control(session)
    }

    pub(super) async fn claim_for_input(&self, session: &str, input: &BrowserInput) -> bool {
        self.start();
        self.manager.claim_for_input(session, input).await
    }

    pub(super) async fn set_takeover(&self, session: &str, take: bool) -> Result<(), BrowserError> {
        self.start();
        self.manager.set_takeover(session, take).await
    }

    /// Deletes the stored profile of `workspace`.
    pub(super) async fn clear_profile(&self, workspace: PathBuf) -> Result<(), BrowserError> {
        self.manager.clear_profile(&workspace).await.map(|_| ())
    }

    pub(super) async fn info(&self, workspace: Option<PathBuf>) -> ServerEvent {
        let detected = tokio::task::spawn_blocking(detect)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|installed| zeal_protocol::DetectedBrowser {
                name: installed.name.to_string(),
                path: installed.path.to_string_lossy().into_owned(),
            })
            .collect();
        let profile_bytes = match workspace {
            Some(workspace) => {
                let manager = Arc::clone(&self.manager);
                let size = tokio::task::spawn_blocking(move || manager.profile_bytes(&workspace));
                tokio::time::timeout(CLOSE_WAIT, size)
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .flatten()
            }
            None => None,
        };
        ServerEvent::BrowserInfo {
            detected,
            profile_bytes,
        }
    }
}

/// What the network settings mean for the browsers.
struct NetworkLists {
    /// What the proxy lets through, besides what `default` does.
    allowed: Vec<HostPattern>,
    /// The addresses of `allowed_origins` that pages may reach: the agent needs no question
    /// to open them. The network list of the sandbox only ever takes from them.
    approved: Vec<HostPattern>,
    blocked: Vec<HostPattern>,
    default: NetDefault,
}

fn network_lists(config: &ZealConfig) -> NetworkLists {
    let lists = |allowed, approved, blocked, default| NetworkLists {
        allowed,
        approved,
        blocked,
        default,
    };
    let closed = |blocked| lists(Vec::new(), Vec::new(), blocked, NetDefault::Deny);
    // A list that cannot be read must not open what it was meant to close.
    let Ok((mut origins, blocked)) = config.browser.patterns() else {
        return closed(Vec::new());
    };
    // Without network access, pages that are already open load nothing more.
    if !config.browser.enabled || !config.sandbox.allow_network {
        return closed(blocked);
    }
    if config.sandbox.network_allowlist.is_empty() {
        return lists(origins.clone(), origins, blocked, NetDefault::Public);
    }
    let Ok(listed) = config.sandbox.allowlist() else {
        return closed(blocked);
    };
    // An origin of the browser adds nothing to the list; it only names a host in full, as
    // a private address needs.
    origins.retain(|origin| listed.iter().any(|entry| entry.covers(origin)));
    let mut allowed = origins.clone();
    allowed.extend(listed);
    lists(allowed, origins, blocked, NetDefault::Deny)
}

async fn run_user_command(
    manager: &BrowserManager,
    session: &str,
    command: UserCommand,
    ticket: u64,
) {
    let result = match command {
        // A failure reaches the client as a status of the page.
        UserCommand::Navigate(workspace, target) => manager
            .open_unless_closed(session, &workspace, &target, true, ticket)
            .await
            .map(|_| ()),
        UserCommand::OpenFirst(workspace, target) => manager
            .open_first(session, &workspace, &target, ticket)
            .await
            .map(|_| ()),
        UserCommand::Input(input) => manager.user_input(session, input).await,
        UserCommand::Watch(watch) => {
            manager.watch(session, watch).await;
            Ok(())
        }
        UserCommand::Close => {
            manager.close(session).await;
            Ok(())
        }
    };
    if let Err(err) = result {
        tracing::debug!(error = %redact_secrets(&err.to_string()), "browser command failed");
    }
}

/// Adds a visit to the history, if the user turned it on.
async fn record_visit(
    store: &Arc<EventStore>,
    config: &LiveConfig,
    workspace: PathBuf,
    url: String,
    title: String,
) {
    let browser = config.current().browser.clone();
    if !browser.save_history {
        return;
    }
    let store = Arc::clone(store);
    let recorded = blocking(move || {
        store.record_browser_visit(
            &workspace.to_string_lossy(),
            &url,
            &title,
            browser.history_retention_days,
            now_unix_secs(),
        )
    })
    .await;
    if let Err(err) = recorded {
        tracing::warn!(error = %redact_secrets(&err.to_string()), "a visit was not recorded");
    }
}

fn envelope(event: PageEvent) -> Option<EventEnvelope> {
    let (session_id, event) = match event {
        PageEvent::Status {
            session_id,
            phase,
            url,
            title,
            taken_over,
            message,
            click,
        } => (
            session_id.clone(),
            ServerEvent::BrowserStatus {
                session_id,
                phase,
                url: url.into(),
                title: title.into(),
                taken_over,
                message: message.map(|message| redact_secrets(&message)),
                click,
            },
        ),
        PageEvent::Frame {
            session_id,
            frame_seq,
            width,
            height,
            jpeg_base64,
        } => (
            session_id.clone(),
            ServerEvent::BrowserFrame {
                session_id,
                frame_seq,
                width,
                height,
                data: jpeg_base64.into(),
            },
        ),
        PageEvent::Log { session_id, entry } => (
            session_id.clone(),
            ServerEvent::BrowserConsoleEvent { session_id, entry },
        ),
        PageEvent::Visit { .. } => return None,
    };
    Some(EventEnvelope {
        session_id,
        seq: 0,
        event,
    })
}

fn unavailable(config: &ZealConfig) -> Option<&'static str> {
    if !config.browser.enabled {
        return Some("the browser is disabled in the settings");
    }
    if !config.sandbox.allow_network {
        return Some("network access is disabled, so the browser is off");
    }
    let found = match &config.browser.executable {
        Some(path) => path.is_file(),
        None => !detect().is_empty(),
    };
    (!found).then_some("no supported browser was found")
}

/// The address that searches the web for `query`.
fn search_url(provider: SearchProvider, query: &str) -> Result<PageUrl, BrowserError> {
    let mut url = url::Url::parse(match provider {
        SearchProvider::Google => "https://www.google.com/search",
        SearchProvider::DuckDuckGo => "https://duckduckgo.com/",
        SearchProvider::Bing => "https://www.bing.com/search",
        SearchProvider::Brave => "https://search.brave.com/search",
    })
    // The message names no part of the search.
    .map_err(|_| BrowserError::Refused("the search address is not valid".to_string()))?;
    url.query_pairs_mut().append_pair("q", query);
    parse_page_url(url.as_str())
}

/// The tool definitions as `(name, description, input schema)`.
fn specs() -> [(&'static str, &'static str, Value); 9] {
    let object = |properties: Value, required: &[&str]| {
        json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        })
    };
    let nothing = || object(json!({}), &[]);
    let text = || json!({ "type": "string" });
    let integer = || json!({ "type": "integer" });
    [
        (
            BROWSER_TOOLS[0],
            "Open an address in Zeal's isolated browser and wait for it to load.",
            object(json!({ "url": text() }), &["url"]),
        ),
        (
            BROWSER_TOOLS[1],
            "Click the element with the reference number of the latest snapshot.",
            object(json!({ "ref": integer() }), &["ref"]),
        ),
        (
            BROWSER_TOOLS[2],
            "Replace the text of an input element; submit presses Enter afterwards.",
            object(
                json!({ "ref": integer(), "text": text(), "submit": { "type": "boolean" } }),
                &["ref", "text"],
            ),
        ),
        (
            BROWSER_TOOLS[3],
            "Scroll the page, or the element with a reference number, by dy pixels.",
            object(json!({ "dy": integer(), "ref": integer() }), &["dy"]),
        ),
        (
            BROWSER_TOOLS[4],
            "Take a picture of the visible part of the page.",
            nothing(),
        ),
        (
            BROWSER_TOOLS[5],
            "Read the page as an outline with reference numbers for its elements.",
            nothing(),
        ),
        (
            BROWSER_TOOLS[6],
            "Run a JavaScript expression in the page and return its value.",
            object(json!({ "expression": text() }), &["expression"]),
        ),
        (
            BROWSER_TOOLS[7],
            "List the latest console messages and exceptions of the page.",
            nothing(),
        ),
        (
            BROWSER_TOOLS[8],
            "List the latest network requests of the page that failed.",
            nothing(),
        ),
    ]
}

/// The tools for the native agent.
pub(super) fn tool_definitions() -> Vec<ExternalToolDef> {
    specs()
        .into_iter()
        .map(|(name, description, input_schema)| ExternalToolDef {
            name: name.to_string(),
            description: description.to_string(),
            input_schema,
        })
        .collect()
}

/// The tools for agents behind the Internal MCP Bridge.
pub(super) fn bridge_definitions() -> Vec<Value> {
    specs()
        .into_iter()
        .map(|(name, description, input_schema)| {
            json!({
                "name": format!("zeal_{name}"),
                "description": description,
                "inputSchema": input_schema
            })
        })
        .collect()
}

/// A browser call whose arguments are read.
enum Call {
    Open(PageUrl),
    Act(PageAction),
}

fn parse_call(tool: &str, args: &Value) -> Result<Call, String> {
    let empty = Map::new();
    let args = match args {
        Value::Object(args) => args,
        Value::Null => &empty,
        _ => return Err("the arguments must be an object".to_string()),
    };
    let allowed: &[&str] = match tool {
        "browser_open" => &["url"],
        "browser_click" => &["ref"],
        "browser_type" => &["ref", "text", "submit"],
        "browser_scroll" => &["dy", "ref"],
        "browser_eval_js" => &["expression"],
        _ => &[],
    };
    if !args.keys().all(|key| allowed.contains(&key.as_str())) {
        let known = match allowed {
            [] => "no arguments".to_string(),
            allowed => format!("only {}", allowed.join(", ")),
        };
        return Err(format!("{tool} takes {known}"));
    }
    // The messages name no value: it may be what the user wants typed.
    let string = |key: &str| {
        args.get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{tool} needs the string '{key}'"))
    };
    let reference = |value: &Value| {
        value
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .map(i64::from)
            .ok_or_else(|| "'ref' must be a reference number of the snapshot".to_string())
    };
    let needed_ref = || {
        args.get("ref")
            .ok_or_else(|| format!("{tool} needs 'ref'"))
            .and_then(reference)
    };
    Ok(match tool {
        "browser_open" => {
            Call::Open(parse_page_url(string("url")?).map_err(|err| err.to_string())?)
        }
        "browser_click" => Call::Act(PageAction::Click {
            r#ref: needed_ref()?,
        }),
        "browser_type" => Call::Act(PageAction::Type {
            r#ref: needed_ref()?,
            text: string("text")?.to_string(),
            submit: match args.get("submit") {
                None => false,
                Some(value) => value
                    .as_bool()
                    .ok_or_else(|| "'submit' must be true or false".to_string())?,
            },
        }),
        "browser_scroll" => Call::Act(PageAction::Scroll {
            dy: args
                .get("dy")
                .and_then(Value::as_i64)
                .and_then(|dy| i32::try_from(dy).ok())
                .ok_or_else(|| "browser_scroll needs the number 'dy'".to_string())?,
            r#ref: args.get("ref").map(reference).transpose()?,
        }),
        "browser_screenshot" => Call::Act(PageAction::Screenshot),
        "browser_dom_snapshot" => Call::Act(PageAction::Snapshot),
        "browser_eval_js" => Call::Act(PageAction::Eval {
            expression: string("expression")?.to_string(),
        }),
        "browser_console_logs" => Call::Act(PageAction::Console),
        "browser_network_requests" => Call::Act(PageAction::Requests),
        _ => return Err(format!("unknown browser tool '{tool}'")),
    })
}

fn kind_of(call: &Call) -> BrowserActionKind {
    match call {
        Call::Open(_) => BrowserActionKind::Open,
        Call::Act(PageAction::Click { .. } | PageAction::Type { .. }) => BrowserActionKind::Act,
        Call::Act(PageAction::Eval { .. }) => BrowserActionKind::Eval,
        Call::Act(_) => BrowserActionKind::Read,
    }
}

/// Who calls, and what decides about the call. Comes from the engine or from the capability
/// token, never from the arguments.
pub(super) struct BrowserCaller {
    pub session_id: String,
    pub agent_id: Option<String>,
    /// Whose browser profile is used.
    pub workspace_root: PathBuf,
    /// Where hooks run.
    pub hook_root: PathBuf,
    pub mode: AutonomyMode,
    pub overlay: PolicyOverlay,
    pub hooks: HookSet,
    /// Registers a hook process so it cannot use privileged commands.
    pub on_spawn: ChildPidCallback,
    pub backend: String,
    /// Whether a person can be asked about this call.
    pub may_ask: bool,
    /// How long a question stays open.
    pub ask_limit: Option<Duration>,
}

/// What a browser call returns to its agent.
pub(super) struct BrowserReply {
    pub text: String,
    pub image: Option<ToolImage>,
    pub is_error: bool,
    /// Whether the call reached the browser, so that page content may be in the reply.
    pub from_page: bool,
}

impl BrowserReply {
    fn refused(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            image: None,
            is_error: true,
            from_page: false,
        }
    }
}

/// Text that a page had a part in: redacted, limited and marked as untrusted data.
fn page_data(text: &str) -> String {
    let redacted = redact_secrets(text);
    let mut short: String = redacted.chars().take(MAX_RESULT_CHARS).collect();
    if short.len() < redacted.len() {
        short.push_str("\n[cut]");
    }
    frame("browser", Trust::Data, &short)
}

fn failed(err: &BrowserError) -> BrowserReply {
    let text = match err {
        // These can quote the page or the address.
        BrowserError::Refused(_) | BrowserError::Cdp(_) | BrowserError::Launch(_) => {
            page_data(&err.to_string())
        }
        err => err.to_string(),
    };
    BrowserReply {
        text,
        image: None,
        is_error: true,
        from_page: true,
    }
}

/// The one way an agent reaches the browser.
///
/// The order is fixed: origin, `pre_tool` hooks, broker, question, audit, and then the call
/// with the origin that was decided about. A cancelled `cancel` ends an open question; the
/// browser itself is never cut off in the middle of a call.
pub(super) async fn call_browser_tool(
    shared: &EngineShared,
    caller: BrowserCaller,
    tool: &str,
    args: Value,
    cancel: &CancellationToken,
) -> BrowserReply {
    let Some(service) = shared.browser.clone() else {
        return BrowserReply::refused("the browser is not available");
    };
    service.start();
    if let Some(reason) = service.unavailable() {
        return BrowserReply::refused(reason);
    }
    let call = match parse_call(tool, &args) {
        Ok(call) => call,
        Err(reason) => return BrowserReply::refused(reason),
    };
    let session = caller.session_id.clone();

    // The origin that is opened, or the one of the page.
    let target = match &call {
        Call::Open(target) => target.clone(),
        Call::Act(_) => match service.manager.origin(&session) {
            Some(page) => page,
            None => return BrowserReply::refused(NOT_OPEN),
        },
    };
    if service.has_user_control(&session) {
        return BrowserReply::refused(BrowserError::TakenOver.to_string());
    }

    let kind = kind_of(&call);
    let raw_args = match args {
        Value::Null => "{}".to_string(),
        args => args.to_string(),
    };
    // What hooks, questions and the audit see: no typed text, expression or query.
    let safe_args = storable_args("native", tool, &raw_args).into_owned();
    let audit = |decision, rule_matched: String, decided_by: &str| PermissionAuditRecord {
        id: Uuid::new_v4().to_string(),
        session_id: caller.session_id.clone(),
        agent_id: caller.agent_id.clone(),
        backend: caller.backend.clone(),
        tool_name: tool.to_string(),
        args_json: safe_args.clone(),
        decision,
        rule_matched,
        decided_by: decided_by.to_string(),
        created_at: now_unix_secs(),
    };

    if let Err(err) = service.manager.check_target(&target) {
        record_audit(
            &shared.store,
            audit(
                PermissionDecision::Deny,
                "browser:address".to_string(),
                "broker:policy",
            ),
        )
        .await;
        return BrowserReply::refused(err.to_string());
    }

    if let Some((hook, detail)) = denied_by_hook(shared, &caller, tool, &safe_args, cancel).await {
        record_audit(
            &shared.store,
            audit(
                PermissionDecision::Deny,
                format!("hook:{hook}"),
                "broker:policy",
            ),
        )
        .await;
        return BrowserReply::refused(format!("blocked by hook '{hook}': {detail}"));
    }

    let origin = target.origin.clone();
    let access = || BrowserAccess {
        session_id: &session,
        action: kind,
        origin: origin.as_str(),
        local: target.local,
        listed: listed(&shared.live_config.current(), &target),
        opened: service.manager.is_approved(&session, &origin),
    };
    let verdict = shared
        .broker
        .evaluate_browser(caller.mode, &access(), &caller.overlay);
    let (decision, rule, decided_by) = match verdict {
        BrokerVerdict::Allow { rule_matched } => {
            (PermissionDecision::AllowOnce, rule_matched, "broker:auto")
        }
        BrokerVerdict::Deny {
            reason,
            rule_matched,
        } => {
            record_audit(
                &shared.store,
                audit(PermissionDecision::Deny, rule_matched, "broker:policy"),
            )
            .await;
            return BrowserReply::refused(reason);
        }
        BrokerVerdict::Ask {
            summary,
            rule_matched,
            ..
        } => {
            if !caller.may_ask {
                record_audit(
                    &shared.store,
                    audit(PermissionDecision::Deny, rule_matched, "broker:policy"),
                )
                .await;
                return BrowserReply::refused(NEEDS_INTERACTIVE);
            }
            let question = Question {
                tool,
                grant: kind.grant_name(origin.as_str()),
                summary,
                detail: match &call {
                    Call::Open(target) => format!("Open {}", display_url(target.url.as_str())),
                    Call::Act(PageAction::Type { text, .. }) => {
                        format!("Type {} characters on {origin}", text.chars().count())
                    }
                    Call::Act(PageAction::Eval { expression }) => {
                        format!("Run on {origin}:\n{expression}")
                    }
                    Call::Act(_) => format!("{tool} on {origin}"),
                },
                // The user must see what runs, but it is never stored.
                stored_detail: match &call {
                    Call::Act(PageAction::Eval { expression }) => Some(format!(
                        "JavaScript expression ({} characters) on {origin}; not stored",
                        expression.chars().count()
                    )),
                    _ => None,
                },
                details: zeal_protocol::PermissionRequestDetails {
                    command: None,
                    paths: Vec::new(),
                    allow_session: true,
                    session_scope: Some(format!(
                        "Browser: {} {origin} in this session",
                        browser_scope_verb(kind)
                    )),
                    rule: Some(rule_matched.clone()),
                },
                audit: audit(PermissionDecision::Deny, rule_matched.clone(), ""),
            };
            let answer = ask(shared, &caller, question, cancel).await;
            if answer.decision == PermissionDecision::Deny {
                record_audit(
                    &shared.store,
                    audit(PermissionDecision::Deny, rule_matched, answer.decided_by),
                )
                .await;
                return BrowserReply::refused(answer.reason);
            }
            (answer.decision, rule_matched, answer.decided_by)
        }
    };
    record_audit(&shared.store, audit(decision, rule, decided_by)).await;

    // The answer may have taken long: the turn, the settings and the rules may differ now.
    if cancel.is_cancelled() || service.stopped() {
        return BrowserReply::refused("the call was cancelled");
    }
    if let Some(reason) = service.unavailable() {
        return BrowserReply::refused(reason);
    }
    if let BrokerVerdict::Deny { reason, .. } =
        shared
            .broker
            .evaluate_browser(caller.mode, &access(), &caller.overlay)
    {
        return BrowserReply::refused(reason);
    }
    // The manager checks the user's control and the origin once more, against the origin
    // that was decided about.
    match call {
        Call::Open(target) => match service
            .manager
            .open(&session, &caller.workspace_root, &target, false)
            .await
        {
            Ok(opened) => {
                let mut text = format!("Opened {}\nTitle: {}", opened.url, opened.title);
                if opened.loading {
                    text.push_str("\nThe page is still loading.");
                }
                push_errors(&mut text, &opened.errors);
                BrowserReply {
                    text: page_data(&text),
                    image: None,
                    is_error: false,
                    from_page: true,
                }
            }
            Err(err) => failed(&err),
        },
        Call::Act(action) => match service.manager.act(&session, &origin, action).await {
            Ok(result) => {
                let mut text = result.text;
                push_errors(&mut text, &result.errors);
                BrowserReply {
                    text: page_data(&text),
                    image: result.image.map(|(media_type, data_base64)| ToolImage {
                        media_type,
                        data_base64,
                    }),
                    is_error: false,
                    from_page: true,
                }
            }
            Err(err) => failed(&err),
        },
    }
}

fn push_errors(text: &mut String, errors: &[zeal_protocol::BrowserLogEntry]) {
    if errors.is_empty() {
        return;
    }
    text.push_str("\nNew errors of the page:");
    for entry in errors {
        text.push_str(&format!("\n- {}: {}", entry.level, entry.text));
        if !entry.url.is_empty() {
            text.push_str(&format!(" ({})", entry.url));
        }
    }
}

/// Whether `target` is in `allowed_origins`, within the network list, and not blocked. A
/// block without a port covers every port.
fn listed(config: &ZealConfig, target: &PageUrl) -> bool {
    let (Some(host), Some(port)) = (target.url.host_str(), target.url.port_or_known_default())
    else {
        return false;
    };
    let lists = network_lists(config);
    lists
        .approved
        .iter()
        .any(|pattern| pattern.matches(host, port))
        && !lists
            .blocked
            .iter()
            .any(|pattern| pattern.blocks(host, port))
}

/// Runs the `pre_tool` hooks. The first that does not exit with 0 denies the call.
async fn denied_by_hook(
    shared: &EngineShared,
    caller: &BrowserCaller,
    tool: &str,
    safe_args: &str,
    cancel: &CancellationToken,
) -> Option<(String, String)> {
    let input: Value = serde_json::from_str(safe_args).unwrap_or(Value::Null);
    for hook in caller
        .hooks
        .stage(HookStage::PreTool)
        .filter(|hook| hook.applies_to(tool, ToolActionKind::External.as_str()))
    {
        let context = HookContext {
            session_id: &caller.session_id,
            workspace_root: &caller.hook_root,
            tool: Some((tool, &input)),
        };
        let outcome = run_hook(hook, context, Some(&caller.on_spawn), cancel).await;
        if !outcome.ok {
            shared
                .emit(
                    &caller.session_id,
                    ServerEvent::HookCompleted {
                        stage: hook.stage,
                        hook: hook.name.clone(),
                        ok: false,
                        detail: outcome.detail.clone(),
                    },
                )
                .await;
            return Some((hook.name.clone(), outcome.detail));
        }
    }
    None
}

struct Question<'a> {
    tool: &'a str,
    /// What "Allow for session" is kept under.
    grant: String,
    summary: String,
    detail: String,
    /// The detail that is stored, if `detail` must not be.
    stored_detail: Option<String>,
    /// Structured metadata for full client-side reviewability.
    details: zeal_protocol::PermissionRequestDetails,
    /// The audit row of a question that is never answered.
    audit: PermissionAuditRecord,
}

fn browser_scope_verb(kind: BrowserActionKind) -> &'static str {
    match kind {
        BrowserActionKind::Read => "read",
        BrowserActionKind::Open => "open",
        BrowserActionKind::Act => "interact with",
        BrowserActionKind::Eval => "run JavaScript on",
    }
}

struct Answer {
    decision: PermissionDecision,
    reason: String,
    decided_by: &'static str,
}

/// Asks the user, the same way as for every other tool.
async fn ask(
    shared: &EngineShared,
    caller: &BrowserCaller,
    question: Question<'_>,
    cancel: &CancellationToken,
) -> Answer {
    let request_id = Uuid::new_v4().to_string();
    let (responder, response) = oneshot::channel();
    shared.pending_permissions.lock().await.insert(
        request_id.clone(),
        PendingPermission {
            session_id: caller.session_id.clone(),
            tool_name: question.grant,
            action: ToolActionKind::External,
            responder,
        },
    );
    let mut open = OpenQuestion {
        shared: shared.clone(),
        request_id: request_id.clone(),
        audit: Some(question.audit),
    };
    let live = shared
        .ask_permission(questions::Question {
            session_id: caller.session_id.clone(),
            request_id: request_id.clone(),
            tool_name: question.tool.to_string(),
            summary: question.summary,
            detail: question.detail,
            stored_detail: question.stored_detail,
            details: Some(question.details),
        })
        .await;

    let limit = async {
        match caller.ask_limit {
            Some(limit) => tokio::time::sleep(limit).await,
            None => std::future::pending().await,
        }
    };
    let answer = tokio::select! {
        biased;
        () = cancel.cancelled() => Answer {
            decision: PermissionDecision::Deny,
            reason: "the call was cancelled".to_string(),
            decided_by: "cancelled",
        },
        response = response => match response {
            Ok((decision, reason, decided_by)) => Answer {
                decision,
                reason: reason.unwrap_or_else(|| "denied by user".to_string()),
                decided_by,
            },
            Err(_) => Answer {
                decision: PermissionDecision::Deny,
                reason: "permission channel closed".to_string(),
                decided_by: "cancelled",
            },
        },
        () = limit => Answer {
            decision: PermissionDecision::Deny,
            reason: "nobody answered the question in time".to_string(),
            decided_by: "cancelled_or_timeout",
        },
    };
    shared.pending_permissions.lock().await.remove(&request_id);
    open.audit = None;
    drop(live);
    let _ = persist_and_broadcast(
        &shared.store,
        &shared.write_lock,
        &shared.tx,
        &caller.session_id,
        ServerEvent::PermissionResolved {
            request_id,
            decision: answer.decision,
            decided_by: answer.decided_by.to_string(),
        },
    )
    .await;
    answer
}

/// Resolves a question whose call was dropped, so that no client keeps it open.
struct OpenQuestion {
    shared: EngineShared,
    request_id: String,
    audit: Option<PermissionAuditRecord>,
}

impl Drop for OpenQuestion {
    fn drop(&mut self) {
        let Some(mut audit) = self.audit.take() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let shared = self.shared.clone();
        let request_id = self.request_id.clone();
        runtime.spawn(async move {
            shared.pending_permissions.lock().await.remove(&request_id);
            let session_id = audit.session_id.clone();
            audit.decided_by = "cancelled_or_timeout".to_string();
            record_audit(&shared.store, audit).await;
            let _ = persist_and_broadcast(
                &shared.store,
                &shared.write_lock,
                &shared.tx,
                &session_id,
                ServerEvent::PermissionResolved {
                    request_id,
                    decision: PermissionDecision::Deny,
                    decided_by: "cancelled_or_timeout".to_string(),
                },
            )
            .await;
        });
    }
}

/// Removes the temporary profiles that runs which no longer live have left. They hold what
/// pages stored.
fn remove_dead_profiles(browsers: &Path) {
    let folders = |path: &Path| {
        std::fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            // The type of a link or junction is not a directory, so none is followed.
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
    };
    for workspace in folders(browsers) {
        for profile in folders(&workspace.path()) {
            let name = profile.file_name();
            let Some(pid) = name
                .to_str()
                .and_then(|name| name.strip_prefix("ephemeral-"))
                .and_then(|rest| rest.split('-').next())
                .and_then(|pid| pid.parse::<u32>().ok())
            else {
                continue;
            };
            if !process_is_gone(pid)
                || std::fs::symlink_metadata(profile.path()).is_ok_and(|meta| !meta.is_dir())
            {
                continue;
            }
            if let Err(err) = std::fs::remove_dir_all(profile.path()) {
                tracing::warn!(error = %err, "could not delete an old browser profile");
            }
        }
    }
}

/// Whether no process has the id `pid`. `false` if that cannot be told.
#[cfg(windows)]
fn process_is_gone(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    if pid == 0 {
        return false;
    }
    // SAFETY: the handle is checked before use and closed once; `code` outlives the call.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            // Any other error, such as access denied, means that there is such a process.
            return GetLastError() == ERROR_INVALID_PARAMETER;
        }
        let mut code = 0_u32;
        let known = GetExitCodeProcess(process, &raw mut code) != 0;
        CloseHandle(process);
        known && code != STILL_ACTIVE as u32
    }
}

#[cfg(unix)]
fn process_is_gone(pid: u32) -> bool {
    let Some(pid) = i32::try_from(pid).ok().filter(|pid| *pid > 0) else {
        return false;
    };
    // SAFETY: signal 0 only asks whether the process exists.
    let found = unsafe { libc::kill(pid, 0) } == 0;
    !found && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

#[cfg(not(any(unix, windows)))]
fn process_is_gone(_pid: u32) -> bool {
    false
}

/// The nine names of the native tools.
pub(super) fn is_browser_tool(name: &str) -> bool {
    BROWSER_TOOLS.contains(&name)
}

/// The browser tool behind a bridge name such as `zeal_browser_open`.
pub(super) fn bridge_tool(name: &str) -> Option<&'static str> {
    bridge_browser_tool(name)
}

fn caller_of_turn(scope: &TurnScope, workspace_root: &Path) -> BrowserCaller {
    BrowserCaller {
        session_id: scope.session_id.clone(),
        agent_id: None,
        workspace_root: workspace_root.to_path_buf(),
        hook_root: scope.workspace_root.clone(),
        mode: scope.autonomy_mode,
        overlay: scope.policy.overlay.clone(),
        hooks: scope.hooks.clone(),
        on_spawn: Arc::clone(&scope.on_spawn),
        backend: scope.backend_name.clone(),
        may_ask: true,
        ask_limit: None,
    }
}

/// Adds the browser tools to those of a turn of the native agent.
pub(super) struct BrowserToolSet {
    defs: Vec<ExternalToolDef>,
    inner: ExternalToolSet,
    shared: EngineShared,
    scope: Arc<TurnScope>,
    workspace_root: PathBuf,
}

impl BrowserToolSet {
    pub(super) fn wrap(
        inner: ExternalToolSet,
        shared: EngineShared,
        scope: Arc<TurnScope>,
        workspace_root: PathBuf,
    ) -> ExternalToolSet {
        let mut defs = inner.definitions().to_vec();
        defs.extend(tool_definitions());
        ExternalToolSet::new(Arc::new(Self {
            defs,
            inner,
            shared,
            scope,
            workspace_root,
        }))
    }
}

impl ExternalTools for BrowserToolSet {
    fn definitions(&self) -> &[ExternalToolDef] {
        &self.defs
    }

    fn call<'a>(
        &'a self,
        name: &'a str,
        input: Value,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = ExternalToolOutput> + Send + 'a>> {
        if !is_browser_tool(name) {
            return self.inner.call(name, input, cancel);
        }
        Box::pin(async move {
            let caller = caller_of_turn(&self.scope, &self.workspace_root);
            let reply = call_browser_tool(&self.shared, caller, name, input, &cancel).await;
            ExternalToolOutput {
                content: reply.text,
                is_error: reply.is_error,
                image: reply.image,
            }
        })
    }
}

/// A browser call of an agent behind the Internal MCP Bridge. Only the root agent of a
/// running interactive turn may ask; every other one is refused what needs a question.
pub(super) async fn call_from_bridge(
    shared: &EngineShared,
    cap: &AgentCapability,
    tool: &str,
    args: Value,
    cancel: &CancellationToken,
) -> BrowserReply {
    let turn = lock(&shared.browser_turns).get(&cap.agent_id).cloned();
    let spawned = Arc::new(Mutex::new(Vec::new()));
    let (on_spawn, on_exit) = shared.pid_hooks();
    let (caller, turn_cancel) = match turn {
        Some(scope) => {
            let mut caller = caller_of_turn(&scope, &cap.workspace_root);
            caller.agent_id = Some(cap.agent_id.clone());
            caller.ask_limit = Some(BRIDGE_ASK_LIMIT);
            (caller, Some(scope.cancel.clone()))
        }
        None => {
            let store = Arc::clone(&shared.store);
            let hooks_dir = shared.hooks_dir.clone();
            let (agent_id, session_id) = (cap.agent_id.clone(), cap.session_id.clone());
            let root = cap.workspace_root.to_string_lossy().into_owned();
            let loaded = blocking(move || {
                let trust = WorkspaceTrust::evaluate(&store, &root);
                let mut hooks = match hooks_dir {
                    Some(dir) => HookSet::load_global(&dir).map_err(CoreError::InvalidData)?,
                    None => HookSet::default(),
                };
                hooks.extend(trust.policy.hooks.clone());
                let backend = match store.get_agent(&agent_id) {
                    Ok(agent) => agent.backend,
                    Err(_) => store.get_session(&session_id)?.active_backend,
                };
                Ok((trust, hooks, backend))
            })
            .await;
            let (trust, hooks, backend) = match loaded {
                Ok(loaded) => loaded,
                Err(err) => return BrowserReply::refused(redact_secrets(&err.to_string())),
            };
            let recorded = Arc::clone(&spawned);
            let caller = BrowserCaller {
                session_id: cap.session_id.clone(),
                agent_id: Some(cap.agent_id.clone()),
                workspace_root: cap.workspace_root.clone(),
                hook_root: cap
                    .worktree_path
                    .clone()
                    .unwrap_or_else(|| cap.workspace_root.clone()),
                mode: cap.autonomy_mode,
                overlay: trust.policy.overlay.clone(),
                hooks,
                on_spawn: Arc::new(move |pid| {
                    lock(&recorded).push(pid);
                    on_spawn(pid);
                }),
                backend: backend.as_str().to_string(),
                may_ask: false,
                ask_limit: None,
            };
            (caller, None)
        }
    };
    // The end of the turn ends an open question as well.
    let token = cancel.child_token();
    let call = call_browser_tool(shared, caller, tool, args, &token);
    tokio::pin!(call);
    let turn_ended = async {
        match &turn_cancel {
            Some(turn) => turn.cancelled().await,
            None => std::future::pending().await,
        }
    };
    let reply = tokio::select! {
        biased;
        () = turn_ended => {
            token.cancel();
            call.await
        }
        reply = &mut call => reply,
    };
    for pid in lock(&spawned).drain(..) {
        on_exit(pid);
    }
    reply
}

impl CoreEngine {
    /// Handles the browser commands of the user.
    pub(super) async fn handle_browser_command(
        &self,
        command: ClientCommand,
    ) -> Result<CommandOutcome, CoreError> {
        // The history is stored data: it can be read and deleted without a browser.
        match &command {
            ClientCommand::GetBrowserHistory {
                workspace_root,
                query,
            } => {
                return self.browser_history(workspace_root, query.expose()).await;
            }
            ClientCommand::DeleteBrowserHistoryEntry {
                workspace_root,
                entry_id,
            } => {
                let (store, id) = (Arc::clone(&self.store), *entry_id);
                let key = history_key(workspace_root);
                let deleted = blocking(move || store.delete_browser_visit(&key, id)).await;
                return Ok(match deleted {
                    Ok(true) => CommandOutcome::Accepted { session_id: None },
                    Ok(false) => rejected("that history entry is already gone"),
                    Err(err) => not_deleted(&err),
                });
            }
            ClientCommand::ClearBrowserHistory { workspace_root } => {
                let store = Arc::clone(&self.store);
                let key = history_key(workspace_root);
                let cleared = blocking(move || store.clear_browser_history(&key)).await;
                return Ok(match cleared {
                    Ok(()) => CommandOutcome::Accepted { session_id: None },
                    Err(err) => not_deleted(&err),
                });
            }
            _ => {}
        }
        let Some(service) = self.browser.clone() else {
            return Ok(rejected("the browser is not available"));
        };
        let accepted = |session_id: Option<String>| Ok(CommandOutcome::Accepted { session_id });
        let queued = |session_id: String, command: UserCommand| {
            if service.queue(&session_id, command) {
                accepted(Some(session_id))
            } else {
                Ok(rejected("too many browser commands are waiting"))
            }
        };
        let session_of = |session_id: String| {
            let store = Arc::clone(&self.store);
            blocking(move || store.get_session(&session_id))
        };
        match command {
            // A browser that is off is reported in its pane, not as a rejection: a client
            // takes a rejection for the answer to whatever it is waiting for.
            ClientCommand::BrowserNavigate { session_id, url } => {
                let target = match parse_page_url(url.expose()) {
                    Ok(target) => target,
                    Err(err) => return Ok(rejected(&err.to_string())),
                };
                let session = session_of(session_id.clone()).await?;
                if let Some(reason) = service.unavailable() {
                    service.notice(&session_id, reason);
                    return accepted(Some(session_id));
                }
                let workspace = PathBuf::from(session.workspace_root);
                queued(session_id, UserCommand::Navigate(workspace, target))
            }
            ClientCommand::OpenBrowserTab { session_id } => {
                let target = match parse_page_url(&service.config.current().browser.new_tab_url) {
                    Ok(target) => target,
                    Err(err) => return Ok(rejected(&err.to_string())),
                };
                let session = session_of(session_id.clone()).await?;
                if let Some(reason) = service.unavailable() {
                    // A page that is open says for itself what became of it.
                    if service.manager.origin(&session_id).is_none() {
                        service.notice(&session_id, reason);
                    }
                    return accepted(Some(session_id));
                }
                let workspace = PathBuf::from(session.workspace_root);
                queued(session_id, UserCommand::OpenFirst(workspace, target))
            }
            ClientCommand::SearchBrowser { session_id, query } => {
                // No message and no log repeats the search.
                let query = query.expose().trim();
                if query.is_empty()
                    || query.chars().count() > MAX_QUERY_CHARS
                    || query.chars().any(char::is_control)
                {
                    return Ok(rejected(
                        "a search must be one line of at most 2048 characters",
                    ));
                }
                let provider = service.config.current().browser.search_provider;
                let target = match search_url(provider, query) {
                    Ok(target) => target,
                    Err(err) => return Ok(rejected(&err.to_string())),
                };
                let session = session_of(session_id.clone()).await?;
                if let Some(reason) = service.unavailable() {
                    service.notice(&session_id, reason);
                    return accepted(Some(session_id));
                }
                let workspace = PathBuf::from(session.workspace_root);
                queued(session_id, UserCommand::Navigate(workspace, target))
            }
            ClientCommand::BrowserUserInput { session_id, input } => {
                // Before it is queued: the agent must stop even while a page is loading.
                if !service.claim_for_input(&session_id, &input).await {
                    // Not a rejection: a client takes one for the answer to another command.
                    return accepted(Some(session_id));
                }
                queued(session_id, UserCommand::Input(input))
            }
            ClientCommand::BrowserTakeover { session_id, take } => {
                session_of(session_id.clone()).await?;
                match service.set_takeover(&session_id, take).await {
                    Ok(()) => accepted(Some(session_id)),
                    Err(err) => Ok(rejected(&err.to_string())),
                }
            }
            ClientCommand::WatchBrowser { session_id, watch } => {
                session_of(session_id.clone()).await?;
                queued(session_id, UserCommand::Watch(watch))
            }
            ClientCommand::ResizeBrowser {
                session_id,
                width,
                height,
                scale_percent,
            } => {
                session_of(session_id.clone()).await?;
                service
                    .manager
                    .resize(&session_id, width, height, scale_percent);
                accepted(Some(session_id))
            }
            ClientCommand::CloseBrowser { session_id } => {
                session_of(session_id.clone()).await?;
                queued(session_id, UserCommand::Close)
            }
            ClientCommand::ClearBrowserProfile { workspace_root } => {
                let service = Arc::clone(&service);
                let cleared = async move {
                    let cleared = service.clear_profile(PathBuf::from(workspace_root)).await;
                    cleared.map_err(|err| redact_secrets(&err.to_string()))
                };
                match cleared_within(CLOSE_WAIT, cleared).await {
                    Ok(()) => accepted(None),
                    Err(reason) => Ok(rejected(&reason)),
                }
            }
            ClientCommand::GetBrowserInfo { workspace_root } => Ok(CommandOutcome::Direct(
                service.info(workspace_root.map(PathBuf::from)).await,
            )),
            _ => Ok(rejected("not a browser command")),
        }
    }
}

/// The result of deleting a profile. After `limit` the deletion goes on, but it is not
/// reported as done: the user may rely on the logins being gone.
async fn cleared_within(
    limit: Duration,
    clearing: impl Future<Output = Result<(), String>> + Send + 'static,
) -> Result<(), String> {
    let clearing = tokio::spawn(async move {
        let result = clearing.await;
        if let Err(reason) = &result {
            tracing::warn!(reason = %reason, "a browser profile was not deleted");
        }
        result
    });
    match tokio::time::timeout(limit, clearing).await {
        Ok(Ok(result)) => result,
        Ok(Err(err)) => Err(format!("the deletion failed: {err}")),
        Err(_) => Err(
            "the profile is still being deleted; open this section again to see whether it is gone"
                .to_string(),
        ),
    }
}

/// The workspace as the history names it, the same way the browser does.
fn history_key(workspace_root: &str) -> String {
    BrowserManager::workspace_key(Path::new(workspace_root))
        .to_string_lossy()
        .into_owned()
}

fn not_deleted(err: &CoreError) -> CommandOutcome {
    rejected(&format!(
        "the history was not deleted: {}",
        redact_secrets(&err.to_string())
    ))
}

impl CoreEngine {
    async fn browser_history(
        &self,
        workspace_root: &str,
        query: &str,
    ) -> Result<CommandOutcome, CoreError> {
        let store = Arc::clone(&self.store);
        let (key, query) = (history_key(workspace_root), query.to_string());
        let days = self.config.current().browser.history_retention_days;
        let entries =
            blocking(move || store.browser_history(&key, &query, days, now_unix_secs())).await?;
        Ok(CommandOutcome::Direct(ServerEvent::BrowserHistory {
            workspace_root: workspace_root.to_string(),
            entries,
        }))
    }
}

fn rejected(reason: &str) -> CommandOutcome {
    CommandOutcome::Rejected {
        reason: reason.to_string(),
    }
}

/// What one client watches, so that live frames stop when the last watcher is gone.
pub struct BrowserWatcher {
    engine: Arc<CoreEngine>,
    watching: HashSet<String>,
}

impl BrowserWatcher {
    /// Records a `WatchBrowser` of a client that may send it. Returns `false` if the command
    /// must not reach the engine, because another client still watches.
    pub fn forward(&mut self, command: &ClientCommand) -> bool {
        let (ClientCommand::WatchBrowser { session_id, watch }, Some(browser)) =
            (command, &self.engine.browser)
        else {
            return true;
        };
        let mut watchers = lock(&browser.watchers);
        if *watch {
            if self.watching.insert(session_id.clone()) {
                *watchers.entry(session_id.clone()).or_default() += 1;
            }
            return true;
        }
        if self.watching.remove(session_id) {
            leave(&mut watchers, session_id)
        } else {
            !watchers.contains_key(session_id)
        }
    }
}

/// Removes one watcher of `session` and returns whether it was the last.
fn leave(watchers: &mut HashMap<String, usize>, session: &str) -> bool {
    let Some(count) = watchers.get_mut(session) else {
        return true;
    };
    *count -= 1;
    let last = *count == 0;
    if last {
        watchers.remove(session);
    }
    last
}

impl Drop for BrowserWatcher {
    fn drop(&mut self) {
        let Some(browser) = &self.engine.browser else {
            return;
        };
        let mut watchers = lock(&browser.watchers);
        for session in self.watching.drain() {
            if leave(&mut watchers, &session) && !browser.stopped() {
                browser.queue_if_running(&session, UserCommand::Watch(false));
            }
        }
    }
}

impl CoreEngine {
    /// The watch bookkeeping of one client connection.
    #[must_use]
    pub fn browser_watcher(self: &Arc<Self>) -> BrowserWatcher {
        BrowserWatcher {
            engine: Arc::clone(self),
            watching: HashSet::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(patterns: &[HostPattern]) -> Vec<String> {
        patterns.iter().map(ToString::to_string).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_profile_is_only_reported_as_deleted_when_it_is() {
        let done = cleared_within(CLOSE_WAIT, async { Ok(()) }).await;
        assert_eq!(done, Ok(()));
        let failed = cleared_within(CLOSE_WAIT, async { Err("in use".to_string()) }).await;
        assert_eq!(failed, Err("in use".to_string()));

        let (finished, on_finish) = tokio::sync::oneshot::channel();
        let slow = cleared_within(CLOSE_WAIT, async move {
            tokio::time::sleep(CLOSE_WAIT * 2).await;
            let _ = finished.send(());
            Ok(())
        });
        let message = slow.await.expect_err("not done yet");
        assert!(message.contains("still being deleted"), "{message}");
        // The deletion was not given up.
        on_finish.await.expect("finished");
    }

    struct NoBrowser;

    impl Launcher for NoBrowser {
        fn launch<'a>(
            &'a self,
            _spec: zeal_browser::launch::LaunchSpec,
        ) -> zeal_browser::manager::BoxFuture<
            'a,
            Result<zeal_browser::manager::Launched, BrowserError>,
        > {
            Box::pin(async { Err(BrowserError::NotFound) })
        }
    }

    #[tokio::test]
    async fn no_queue_stays_behind_the_commands_of_a_session() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let service = BrowserService::new(
            dir.path().to_path_buf(),
            LiveConfig::new(ZealConfig::default()),
            Arc::new(NoBrowser),
            broadcast::channel(EVENT_CAPACITY).0,
            Arc::new(EventStore::open(&dir.path().join("zeal.db")).expect("db")),
        );
        for command in [UserCommand::Watch(true), UserCommand::Close] {
            assert!(service.queue("s1", command));
        }
        tokio::time::timeout(Duration::from_secs(30), async {
            while !lock(&service.queues).is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the queue is dropped");
    }

    #[tokio::test]
    async fn pointer_moves_do_not_fill_the_queue() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let service = BrowserService::new(
            dir.path().to_path_buf(),
            LiveConfig::new(ZealConfig::default()),
            Arc::new(NoBrowser),
            broadcast::channel(EVENT_CAPACITY).0,
            Arc::new(EventStore::open(&dir.path().join("zeal.db")).expect("db")),
        );
        let mouse = |kind, x| {
            UserCommand::Input(BrowserInput::Mouse {
                kind,
                x,
                y: 0,
                click_count: 1,
                page: (1280, 800),
            })
        };
        // Nothing runs before the first await, as while a page loads.
        assert!(service.queue("s1", mouse(BrowserMouseKind::Down, 0)));
        for x in 0..200 {
            assert!(service.queue("s1", mouse(BrowserMouseKind::Move, x)));
        }
        assert!(service.queue("s1", mouse(BrowserMouseKind::Up, 199)));
        let queues = lock(&service.queues);
        let kinds: Vec<_> = queues["s1"]
            .iter()
            .filter_map(|command| match command {
                UserCommand::Input(BrowserInput::Mouse { kind, x, .. }) => Some((*kind, *x)),
                _ => None,
            })
            .collect();
        assert_eq!(
            kinds,
            [
                (BrowserMouseKind::Down, 0),
                (BrowserMouseKind::Move, 199),
                (BrowserMouseKind::Up, 199),
            ]
        );
    }

    #[test]
    fn the_browser_follows_the_list() {
        let mut config = ZealConfig::default();
        config.browser.allowed_origins = vec!["a.test".into(), "10.0.0.1:8080".into()];
        config.browser.blocked_origins = vec!["b.test".into()];
        let lists = network_lists(&config);
        assert_eq!(lists.default, NetDefault::Public);
        assert_eq!(texts(&lists.allowed), ["a.test", "10.0.0.1:8080"]);
        assert_eq!(texts(&lists.approved), ["a.test", "10.0.0.1:8080"]);

        config.sandbox.network_allowlist = vec!["*.c.test".into(), "a.test".into()];
        let lists = network_lists(&config);
        assert_eq!(lists.default, NetDefault::Deny);
        // The origin that the list does not have is left out.
        assert_eq!(texts(&lists.allowed), ["a.test", "*.c.test", "a.test"]);
        // The list itself approves nothing.
        assert_eq!(texts(&lists.approved), ["a.test"]);
        assert_eq!(texts(&lists.blocked), ["b.test"]);
    }

    #[test]
    fn a_list_that_cannot_be_read_closes_the_browser() {
        let mut config = ZealConfig::default();
        config.browser.allowed_origins = vec!["a.test".into()];
        config.sandbox.network_allowlist = vec!["a.test".into(), "not a host".into()];
        let lists = network_lists(&config);
        assert_eq!(lists.default, NetDefault::Deny);
        assert!(lists.allowed.is_empty() && lists.approved.is_empty());

        config.sandbox.network_allowlist = Vec::new();
        config.browser.blocked_origins = vec!["not a host".into()];
        let lists = network_lists(&config);
        assert_eq!(lists.default, NetDefault::Deny);
        assert!(lists.allowed.is_empty() && lists.approved.is_empty());
    }
}
