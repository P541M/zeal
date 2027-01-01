//! Lifetime of browsers and pages, the network gate, and live frames.
//!
//! One browser runs per workspace, with one page per session. Each browser has a task
//! that reads its events. That task never waits for a command: the reader of the pipe
//! waits for it, so the reply could not arrive.
//!
//! The local gate of the proxy is open only while no page of the browser may run content
//! of a public site. It closes before such content can load: every top-level request is
//! paused, and a page that changes between local and public loses its history, so no
//! document can come back without a request.

use crate::BrowserError;
use crate::cdp::{CdpClient, CdpEvent};
use crate::detect::detect;
use crate::host::{BrowserProcess, ProcessCallbacks, spawn_browser};
use crate::launch::LaunchSpec;
use crate::logs::from_cdp;
pub use crate::page::{ActionResult, OpenResult, PageAction};
use crate::page::{Page, PageState, Viewport, is_public, origin_of};
use crate::url_policy::{Hop, Origin, PageUrl, decide_hop, display_url, parse_page_url};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};
use zeal_protocol::{
    BrowserInput, BrowserLogEntry, BrowserLogKind, BrowserMouseKind, BrowserPhase, redact_secrets,
};
use zeal_sandbox::SandboxRunner;
use zeal_sandbox::net_policy::{
    AddressRule, HostPattern, HostVerdict, NetDefault, NetPolicy, check_address,
};
use zeal_sandbox::proxy::NetProxy;

const LOAD_WAIT: Duration = Duration::from_secs(15);
const STEP_WAIT: Duration = Duration::from_secs(10);
const EXIT_WAIT: Duration = Duration::from_secs(5);
const IDLE_CLOSE: Duration = Duration::from_secs(600);
const FRAME_INTERVAL: Duration = Duration::from_millis(80);
const MAX_FRAME_BYTES: usize = 1024 * 1024;
const ATTACHED_ERRORS: usize = 20;
const MAX_TRACKED_REQUESTS: usize = 500;
/// Why the local gate stays closed for good, and what helps.
const STUCK: &str = "local pages stay closed because a page or its service workers could not \
                     be stopped; close the browser in every session of this workspace to open \
                     them again";

/// A boxed future, for [`Launcher`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Settings of the browsers. The lists and the zoom apply at once, the rest at the next
/// browser start.
#[derive(Debug, Clone)]
pub struct BrowserOptions {
    pub executable: Option<PathBuf>,
    pub mobile: bool,
    pub headless: bool,
    pub ephemeral: bool,
    pub attach_errors: bool,
    /// Zoom of every page, in percent.
    pub zoom_percent: u16,
    /// What the proxy lets through, besides what `default` does. It approves nothing.
    pub allowed: Vec<HostPattern>,
    /// Addresses that the agent may open without a question.
    pub approved: Vec<HostPattern>,
    pub blocked: Vec<HostPattern>,
    pub default: NetDefault,
    /// Loopback ports that no page may reach.
    pub internal_deny: Vec<u16>,
}

impl Default for BrowserOptions {
    fn default() -> Self {
        Self {
            executable: None,
            mobile: false,
            headless: true,
            ephemeral: false,
            attach_errors: true,
            zoom_percent: 100,
            allowed: Vec::new(),
            approved: Vec::new(),
            blocked: Vec::new(),
            default: NetDefault::Public,
            internal_deny: Vec::new(),
        }
    }
}

impl BrowserOptions {
    fn policy(&self) -> NetPolicy {
        NetPolicy {
            default: self.default,
            allow: self.allowed.clone(),
            block: self.blocked.clone(),
            internal_allow: Vec::new(),
            internal_deny: self.internal_deny.clone(),
        }
    }

    /// The refusals that hold for every top-level address, whoever asks for it. The proxy
    /// checks again, with the addresses that the name resolves to.
    fn check_target(&self, target: &PageUrl) -> Result<(), BrowserError> {
        let Some(host) = target.url.host_str() else {
            return Ok(()); // about:blank
        };
        let port = target.url.port_or_known_default().unwrap_or_default();
        let refused = || BrowserError::Refused(format!("{} is not allowed", target.origin));
        let HostVerdict::Allow(rule) = self.policy().check_host(host, port, true) else {
            return Err(refused());
        };
        let literal = host.trim_start_matches('[').trim_end_matches(']');
        if let Ok(address) = literal.parse()
            && !check_address(
                address,
                AddressRule {
                    loopback: target.local,
                    ..rule
                },
            )
        {
            return Err(refused());
        }
        Ok(())
    }
}

/// A started browser.
pub struct Launched {
    pub client: CdpClient,
    pub events: mpsc::Receiver<CdpEvent>,
    pub process: Option<BrowserProcess>,
}

/// Starts browsers.
pub trait Launcher: Send + Sync {
    fn launch<'a>(&'a self, spec: LaunchSpec) -> BoxFuture<'a, Result<Launched, BrowserError>>;
}

/// Starts a browser process through the helper.
pub struct ProcessLauncher {
    pub host_exe: PathBuf,
    pub callbacks: ProcessCallbacks,
}

impl Launcher for ProcessLauncher {
    fn launch<'a>(&'a self, spec: LaunchSpec) -> BoxFuture<'a, Result<Launched, BrowserError>> {
        Box::pin(async move {
            let (process, stdin, stdout) = spawn_browser(&self.host_exe, &spec, &self.callbacks)?;
            let (client, events) = CdpClient::start(stdout, stdin);
            Ok(Launched {
                client,
                events,
                process: Some(process),
            })
        })
    }
}

/// What a client should learn about the pages. Addresses have no query or fragment.
#[derive(Clone)]
pub enum PageEvent {
    Status {
        session_id: String,
        phase: BrowserPhase,
        url: String,
        title: String,
        taken_over: bool,
        message: Option<String>,
        /// Page point of the agent's last click.
        click: Option<(i32, i32)>,
    },
    Frame {
        session_id: String,
        frame_seq: u64,
        width: u32,
        height: u32,
        jpeg_base64: String,
    },
    Log {
        session_id: String,
        entry: BrowserLogEntry,
    },
    /// A page finished loading in a browser that keeps its profile. It comes before the
    /// status of that page. `url` is the whole address: keep only what is safe to store.
    Visit {
        workspace: PathBuf,
        url: String,
        title: String,
    },
}

impl fmt::Debug for PageEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Status {
                session_id,
                phase,
                taken_over,
                ..
            } => f
                .debug_struct("Status")
                .field("session_id", session_id)
                .field("phase", phase)
                .field("taken_over", taken_over)
                .finish_non_exhaustive(),
            Self::Frame {
                session_id,
                frame_seq,
                jpeg_base64,
                ..
            } => f
                .debug_struct("Frame")
                .field("session_id", session_id)
                .field("frame_seq", frame_seq)
                .field("bytes", &jpeg_base64.len())
                .finish_non_exhaustive(),
            // The address can hold a token.
            Self::Visit { .. } => f.debug_struct("Visit").finish_non_exhaustive(),
            Self::Log { session_id, entry } => f
                .debug_struct("Log")
                .field("session_id", session_id)
                .field("seq", &entry.seq)
                .finish_non_exhaustive(),
        }
    }
}

/// What the manager knows about a Zeal session, with or without a page.
#[derive(Default)]
struct Session {
    /// Origins that the agent opened with approval.
    approved: HashSet<Origin>,
    taken_over: Arc<AtomicBool>,
    watched: bool,
    page: Option<Arc<Page>>,
    /// Measured logical size and display scale percent of the pane showing this session.
    pane: Option<(u32, u32, u16)>,
    /// How often the browser of this session was asked to close.
    closes: u64,
}

#[derive(Default)]
struct Workspace {
    /// Makes starts, new pages and closes run one after another. No event needs it.
    lifecycle: tokio::sync::Mutex<()>,
    running: Mutex<Option<Arc<Browser>>>,
}

/// Page targets that the browser attached and whose creator has not taken them yet.
#[derive(Default)]
struct Attached {
    creating: usize,
    by_target: HashMap<String, String>,
}

struct Browser {
    client: CdpClient,
    proxy: NetProxy,
    mobile: bool,
    attach_errors: bool,
    /// Declared before `ephemeral`, so the processes end before their profile is deleted.
    process: Mutex<Option<BrowserProcess>>,
    ephemeral: Option<TempProfile>,
    /// Pages by cdp session.
    pages: Mutex<HashMap<String, Arc<Page>>>,
    /// Number of pages that are being closed. Guards every change of the gate.
    closing: Mutex<usize>,
    attached: Mutex<Attached>,
    /// Cdp sessions of pages that are asked to close and are not gone yet.
    leaving: Mutex<HashSet<String>>,
    /// Signals changes of `attached` and `leaving`.
    attached_changed: watch::Sender<()>,
    last_used: Mutex<Instant>,
    seen_drops: AtomicU64,
    /// Set when a page could not be cleaned up, so the gate stays closed.
    stuck: Arc<AtomicBool>,
}

/// A profile that is deleted with its browser.
struct TempProfile(PathBuf);

impl Drop for TempProfile {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_dir_all(&self.0)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(error = %err, "could not delete a temporary browser profile");
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

impl Browser {
    fn touch(&self) {
        *lock(&self.last_used) = Instant::now();
    }

    fn pages(&self) -> Vec<Arc<Page>> {
        lock(&self.pages).values().cloned().collect()
    }

    /// Whether something keeps the local gate closed that only a new browser ends.
    fn is_stuck(&self) -> bool {
        self.stuck.load(Ordering::SeqCst) || self.pages().iter().any(|page| page.state().unsealed)
    }

    /// Opens or closes the local gate, as the pages require.
    fn update_gate(&self) {
        let closing = lock(&self.closing);
        let public = *closing > 0 || self.pages().iter().any(|page| page.state().public());
        self.proxy.set_loopback(!public);
    }

    /// The address of another page that keeps the gate closed.
    fn public_elsewhere(&self, own: &Page) -> Option<String> {
        self.pages()
            .iter()
            .filter(|page| page.cdp_session != own.cdp_session)
            .find_map(|page| {
                let state = page.state();
                state.public().then(|| {
                    let url = state.pending.as_deref().filter(|url| is_public(url));
                    display_url(url.unwrap_or(&state.url))
                })
            })
    }

    /// Closes the target of a page in `leaving` and waits until it is gone: the browser
    /// confirms the command before that. Returns whether it is gone.
    async fn close_page(&self, page: &Page) -> bool {
        let mut changed = self.attached_changed.subscribe();
        let params = json!({ "targetId": page.target });
        if let Err(err) = self.client.call(None, "Target.closeTarget", params).await {
            tracing::debug!(error = %err, "could not close a browser page");
        }
        let gone = timeout(STEP_WAIT, async {
            while lock(&self.leaving).contains(&page.cdp_session) {
                if changed.changed().await.is_err() || self.client.is_closed() {
                    return false;
                }
            }
            true
        })
        .await
        .unwrap_or(false);
        if !gone {
            self.stuck.store(true, Ordering::SeqCst);
            tracing::warn!("a browser page did not close; local pages stay closed");
        }
        gone
    }

    /// Lets the gate open again after a page is gone, once the service workers that it may
    /// have left are stopped. If no page can do that, the gate stays closed.
    async fn page_left(&self) {
        for page in self.pages() {
            if stop_workers(&page).await.is_ok() {
                *lock(&self.closing) -= 1;
                self.update_gate();
                return;
            }
        }
        self.stuck.store(true, Ordering::SeqCst);
        tracing::warn!("could not stop service workers; local pages stay closed");
    }

    fn send(&self, method: &'static str, params: Value) {
        let client = self.client.clone();
        tokio::spawn(async move {
            if let Err(err) = client.call(None, method, params).await {
                tracing::debug!(method, error = %err, "browser command failed");
            }
        });
    }
}

/// All browsers of this process.
pub struct BrowserManager {
    state_dir: PathBuf,
    launcher: Arc<dyn Launcher>,
    events: mpsc::Sender<PageEvent>,
    options: Mutex<BrowserOptions>,
    sessions: Mutex<HashMap<String, Session>>,
    workspaces: Mutex<HashMap<PathBuf, Arc<Workspace>>>,
    /// For the tasks of the manager.
    weak: Weak<BrowserManager>,
}

impl BrowserManager {
    pub fn new(
        state_dir: PathBuf,
        launcher: Arc<dyn Launcher>,
        events: mpsc::Sender<PageEvent>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|weak| Self {
            state_dir,
            launcher,
            events,
            options: Mutex::new(BrowserOptions::default()),
            sessions: Mutex::new(HashMap::new()),
            workspaces: Mutex::new(HashMap::new()),
            weak: weak.clone(),
        })
    }

    pub fn set_options(&self, options: BrowserOptions) {
        let policy = options.policy();
        let zoom = options.zoom_percent;
        let zoomed = std::mem::replace(&mut *lock(&self.options), options).zoom_percent != zoom;
        for workspace in self.workspaces() {
            if let Some(browser) = lock(&workspace.running).as_ref() {
                browser.proxy.set_policy(policy.clone());
            }
        }
        if zoomed {
            self.refresh_viewports(|_| true);
        }
    }

    /// Fits the browser page of `session` to a pane of logical size `width`x`height` at
    /// `scale_percent`.
    pub fn resize(&self, session: &str, width: u32, height: u32, scale_percent: u16) {
        let pane = Some((width, height, scale_percent));
        {
            let mut sessions = lock(&self.sessions);
            let entry = sessions.entry(session.to_string()).or_default();
            if entry.pane == pane {
                return;
            }
            entry.pane = pane;
        }
        self.refresh_viewports(|page| page.session == session);
    }

    fn viewport_of(&self, session: &str, mobile: bool) -> Viewport {
        let pane = lock(&self.sessions)
            .get(session)
            .and_then(|entry| entry.pane);
        Viewport::new(mobile, self.options().zoom_percent, pane)
    }

    fn refresh_viewports(&self, wanted: impl Fn(&Page) -> bool) {
        let mut pages = Vec::new();
        for workspace in self.workspaces() {
            if let Some(browser) = lock(&workspace.running).as_ref() {
                pages.extend(
                    browser
                        .pages()
                        .into_iter()
                        .filter(|page| wanted(page))
                        .map(|page| (page, browser.mobile)),
                );
            }
        }
        // Without a runtime there are no pages.
        let (Some(manager), Ok(runtime)) =
            (self.weak.upgrade(), tokio::runtime::Handle::try_current())
        else {
            return;
        };
        for (page, mobile) in pages {
            let manager = Arc::clone(&manager);
            runtime.spawn(async move { manager.apply_viewport(&page, mobile).await });
        }
    }

    /// Gives an open page the viewport of its session and settings.
    async fn apply_viewport(&self, page: &Page, mobile: bool) {
        {
            // Not between the place of an element and the click on it, of the agent or the user.
            let _turn = page.turn.lock().await;
            let _input = page.input_turn.lock().await;
            // Read after the wait, so that quick changes end at the last one.
            let previous = page.viewport();
            let next = self.viewport_of(&page.session, mobile);
            if next == previous {
                return;
            }
            let zoomed = next.zoom_percent != previous.zoom_percent;
            let changed = page
                .call("Emulation.setDeviceMetricsOverride", next.metrics())
                .await;
            match changed {
                Ok(_) => {
                    *lock(&page.viewport) = next;
                    page.update(|state| state.click = None);
                    if zoomed {
                        self.notice(&page.session, None);
                    }
                }
                Err(err) => {
                    if zoomed {
                        tracing::warn!(error = %err, "could not change the zoom");
                        self.notice(
                            &page.session,
                            Some("the zoom could not be changed".to_string()),
                        );
                    } else {
                        tracing::warn!(error = %err, "could not resize the page");
                    }
                    return;
                }
            }
        }
        self.sync_screencast(page).await;
    }

    async fn sync_screencast(&self, page: &Page) {
        let mut casting = page.casting.lock().await;
        if *casting {
            if let Err(err) = page.call("Page.stopScreencast", json!({})).await {
                tracing::debug!(error = %err, "could not stop the screencast");
            }
            *casting = false;
        }
        if self.watched(&page.session) {
            // Set first: a start that timed out or was cancelled may still take effect.
            *casting = true;
            start_screencast(page).await;
        }
    }

    /// Reports the page of `session` in the phase it has, with `message`.
    pub fn notice(&self, session: &str, message: Option<String>) {
        let phase = match self.page(session) {
            Some(page) => page.state().phase.unwrap_or(BrowserPhase::Ready),
            None => BrowserPhase::Closed,
        };
        self.status(session, phase, message);
    }

    fn options(&self) -> BrowserOptions {
        lock(&self.options).clone()
    }

    fn workspaces(&self) -> Vec<Arc<Workspace>> {
        lock(&self.workspaces).values().cloned().collect()
    }

    fn workspace(&self, key: &Path) -> Arc<Workspace> {
        Arc::clone(lock(&self.workspaces).entry(key.to_path_buf()).or_default())
    }

    fn page(&self, session: &str) -> Option<Arc<Page>> {
        lock(&self.sessions).get(session)?.page.clone()
    }

    fn taken_over(&self, session: &str) -> bool {
        lock(&self.sessions)
            .get(session)
            .is_some_and(|session| session.taken_over.load(Ordering::SeqCst))
    }

    fn watched(&self, session: &str) -> bool {
        lock(&self.sessions)
            .get(session)
            .is_some_and(|session| session.watched)
    }

    /// Refuses the addresses that nobody may open, before anyone is asked about one.
    pub fn check_target(&self, target: &PageUrl) -> Result<(), BrowserError> {
        self.options().check_target(target)
    }

    /// Whether the user has control of the page of `session`.
    #[must_use]
    pub fn has_user_control(&self, session: &str) -> bool {
        self.taken_over(session)
    }

    /// The address of the page of `session`.
    pub fn origin(&self, session: &str) -> Option<PageUrl> {
        let page = self.page(session)?;
        let url = page.state().url.clone();
        parse_page_url(&url).ok()
    }

    /// Whether the agent of `session` may navigate to `origin` without a question.
    pub fn is_approved(&self, session: &str, origin: &Origin) -> bool {
        let Ok(page) = parse_page_url(origin.as_str()) else {
            return false;
        };
        if page.local {
            return true;
        }
        if lock(&self.sessions)
            .get(session)
            .is_some_and(|session| session.approved.contains(origin))
        {
            return true;
        }
        let options = self.options();
        let (Some(host), Some(port)) = (page.url.host_str(), page.url.port_or_known_default())
        else {
            return false;
        };
        options
            .approved
            .iter()
            .any(|pattern| pattern.matches(host, port))
            && !options
                .blocked
                .iter()
                .any(|pattern| pattern.blocks(host, port))
    }

    fn emit(&self, event: PageEvent) {
        // A status must arrive; frames and log entries may be lost.
        if let Err(mpsc::error::TrySendError::Full(event @ PageEvent::Status { .. })) =
            self.events.try_send(event)
        {
            let events = self.events.clone();
            tokio::spawn(async move {
                let _ = events.send(event).await;
            });
        }
    }

    fn status(&self, session: &str, phase: BrowserPhase, message: Option<String>) {
        let (url, title, click, stuck) = self
            .page(session)
            .map(|page| {
                let mut state = page.state();
                state.phase = Some(phase);
                (
                    display_url(&state.url),
                    redact_secrets(&state.title),
                    state.click,
                    state.unsealed || page.stuck.load(Ordering::SeqCst),
                )
            })
            .unwrap_or_default();
        let message = message.or_else(|| stuck.then(|| STUCK.to_string()));
        self.emit(PageEvent::Status {
            session_id: session.to_string(),
            phase,
            url,
            title,
            taken_over: self.taken_over(session),
            message,
            click,
        });
    }

    /// Tells every session of the browser why its local pages stay closed.
    fn report_stuck(&self, browser: &Browser) {
        if !browser.is_stuck() {
            return;
        }
        for page in browser.pages() {
            let phase = page.state().phase.unwrap_or(BrowserPhase::Ready);
            self.status(&page.session, phase, Some(STUCK.to_string()));
        }
    }

    fn profile_root(&self, key: &Path) -> PathBuf {
        self.state_dir.join("browser").join(path_hash(key))
    }

    /// Returns the running browser of the workspace, or starts one. The caller holds the
    /// lifecycle turn.
    async fn ensure_browser(
        &self,
        workspace: &Workspace,
        key: &Path,
        session: &str,
    ) -> Result<Arc<Browser>, BrowserError> {
        let running = lock(&workspace.running).clone();
        if let Some(browser) = running {
            if !browser.client.is_closed() {
                return Ok(browser);
            }
            self.browser_died(&browser);
        }

        let options = self.options();
        let executable = match &options.executable {
            Some(path) => path.clone(),
            None => detect()
                .into_iter()
                .next()
                .map(|installed| installed.path)
                .ok_or(BrowserError::NotFound)?,
        };
        if canonical(&executable).starts_with(key) {
            return Err(BrowserError::Refused(
                "the browser must not be a program inside the workspace".to_string(),
            ));
        }
        self.emit(PageEvent::Status {
            session_id: session.to_string(),
            phase: BrowserPhase::Starting,
            url: String::new(),
            title: String::new(),
            taken_over: self.taken_over(session),
            message: None,
            click: None,
        });

        let root = self.profile_root(key);
        let profile = if options.ephemeral {
            root.join(unique_name("ephemeral"))
        } else {
            root.join("profile")
        };
        SandboxRunner::create_private_temp_dir(&profile)
            .map_err(|err| BrowserError::Launch(err.to_string()))?;
        let ephemeral = options.ephemeral.then(|| TempProfile(profile.clone()));
        let proxy = NetProxy::start(options.policy())
            .map_err(|err| BrowserError::Launch(err.to_string()))?;
        let launched = self
            .launcher
            .launch(LaunchSpec {
                executable,
                profile_dir: profile,
                proxy_port: proxy.port(),
                headless: options.headless,
            })
            .await?;
        let Launched {
            client,
            events,
            process,
        } = launched;
        // `process` is dropped, and so killed, if the browser does not answer.
        match client.call(None, "Browser.getVersion", json!({})).await {
            Ok(_) => {}
            Err(BrowserError::Closed | BrowserError::Timeout) => {
                return Err(BrowserError::Launch(
                    "the browser did not answer; its profile may be in use by another browser"
                        .to_string(),
                ));
            }
            Err(err) => return Err(err),
        }
        let browser = Arc::new(Browser {
            client: client.clone(),
            proxy,
            mobile: options.mobile,
            attach_errors: options.attach_errors,
            process: Mutex::new(process),
            ephemeral,
            pages: Mutex::new(HashMap::new()),
            closing: Mutex::new(0),
            attached: Mutex::new(Attached::default()),
            leaving: Mutex::new(HashSet::new()),
            attached_changed: watch::Sender::new(()),
            last_used: Mutex::new(Instant::now()),
            seen_drops: AtomicU64::new(0),
            stuck: Arc::default(),
        });
        tokio::spawn(read_events(
            self.weak.clone(),
            Arc::downgrade(&browser),
            events,
        ));
        for (method, params) in [
            ("Browser.setDownloadBehavior", json!({ "behavior": "deny" })),
            // Grants nothing and so refuses every permission that a page asks for.
            ("Browser.grantPermissions", json!({ "permissions": [] })),
            (
                "Target.setAutoAttach",
                json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true }),
            ),
        ] {
            client.call(None, method, params).await?;
        }
        *lock(&workspace.running) = Some(Arc::clone(&browser));
        tokio::spawn(close_when_idle(
            self.weak.clone(),
            key.to_path_buf(),
            Arc::downgrade(&browser),
        ));
        Ok(browser)
    }

    async fn create_page(
        &self,
        browser: &Arc<Browser>,
        session: &str,
    ) -> Result<Arc<Page>, BrowserError> {
        lock(&browser.attached).creating += 1;
        let created = self.create_target(browser).await;
        let strays: Vec<String> = {
            let mut attached = lock(&browser.attached);
            attached.creating -= 1;
            if attached.creating == 0 {
                attached
                    .by_target
                    .drain()
                    .map(|(target, _)| target)
                    .collect()
            } else {
                Vec::new()
            }
        };
        for target in strays {
            browser.send("Target.closeTarget", json!({ "targetId": target }));
        }
        let (target, cdp_session) = created?;

        let taken_over = Arc::clone(
            &lock(&self.sessions)
                .entry(session.to_string())
                .or_default()
                .taken_over,
        );
        let (acks, ack_queue) = mpsc::unbounded_channel();
        tokio::spawn(acknowledge(
            browser.client.clone(),
            cdp_session.clone(),
            ack_queue,
        ));
        let page = Arc::new(Page {
            session: session.to_string(),
            cdp_session: cdp_session.clone(),
            target: target.clone(),
            client: browser.client.clone(),
            state: Mutex::new(PageState {
                url: "about:blank".to_string(),
                ..PageState::default()
            }),
            changed: watch::Sender::new(()),
            taken_over,
            turn: tokio::sync::Mutex::new(()),
            input_turn: tokio::sync::Mutex::new(()),
            viewport: Mutex::new(Viewport::new(browser.mobile, 100, None)),
            casting: tokio::sync::Mutex::new(false),
            main_frame: OnceLock::new(),
            acks,
            frames: AtomicU64::new(0),
            stuck: Arc::clone(&browser.stuck),
        });
        // Registered first: events of the page may follow each command.
        lock(&browser.pages).insert(cdp_session.clone(), Arc::clone(&page));
        // Held while the viewport is read and set, so that a change meanwhile comes after it.
        let turn = page.turn.lock().await;
        let set_up = page.setup(self.viewport_of(session, browser.mobile)).await;
        drop(turn);
        if let Err(err) = set_up {
            lock(&browser.pages).remove(&cdp_session);
            browser.send("Target.closeTarget", json!({ "targetId": target }));
            return Err(err);
        }
        let watched = {
            let mut sessions = lock(&self.sessions);
            let entry = sessions.entry(session.to_string()).or_default();
            entry.page = Some(Arc::clone(&page));
            entry.watched
        };
        browser.update_gate();
        if watched {
            self.sync_screencast(&page).await;
        }
        Ok(page)
    }

    /// Creates a page target and returns it with the cdp session that was attached to it.
    async fn create_target(&self, browser: &Browser) -> Result<(String, String), BrowserError> {
        let mut changed = browser.attached_changed.subscribe();
        // Each page gets its own window: a tab in the background renders nothing.
        let reply = browser
            .client
            .call(
                None,
                "Target.createTarget",
                json!({ "url": "about:blank", "newWindow": true }),
            )
            .await?;
        let target = reply
            .get("targetId")
            .and_then(Value::as_str)
            .ok_or_else(|| BrowserError::Cdp("no page was created".to_string()))?
            .to_string();
        let session = timeout(STEP_WAIT, async {
            loop {
                if let Some(session) = lock(&browser.attached).by_target.remove(&target) {
                    return Ok(session);
                }
                if changed.changed().await.is_err() || browser.client.is_closed() {
                    return Err(BrowserError::Closed);
                }
            }
        })
        .await
        .map_err(|_| BrowserError::Timeout)??;
        Ok((target, session))
    }

    /// The browser and page of `session`, started as needed, and whether the page is new.
    async fn open_page(
        &self,
        session: &str,
        workspace: &Path,
    ) -> Result<(Arc<Browser>, Arc<Page>, bool), BrowserError> {
        let key = canonical(workspace);
        let workspace = self.workspace(&key);
        let _turn = workspace.lifecycle.lock().await;
        let browser = self.ensure_browser(&workspace, &key, session).await?;
        let existing = self
            .page(session)
            .filter(|page| lock(&browser.pages).contains_key(&page.cdp_session));
        let created = existing.is_none();
        let page = match existing {
            Some(page) => page,
            None => self.create_page(&browser, session).await?,
        };
        browser.touch();
        Ok((browser, page, created))
    }

    /// Opens `target`. `by_user` marks an address that the user typed; otherwise the caller
    /// has the approval of the user for it.
    pub async fn open(
        &self,
        session: &str,
        workspace: &Path,
        target: &PageUrl,
        by_user: bool,
    ) -> Result<OpenResult, BrowserError> {
        let ticket = self.ticket(session);
        self.open_unless_closed(session, workspace, target, by_user, ticket)
            .await
    }

    /// The number to pass to [`Self::open_unless_closed`] for an address that is opened later.
    #[must_use]
    pub fn ticket(&self, session: &str) -> u64 {
        lock(&self.sessions)
            .get(session)
            .map_or(0, |session| session.closes)
    }

    /// Gives up the loads of `session` that are running or waiting, because its browser is
    /// about to be closed. [`Self::close`] must follow.
    pub fn request_close(&self, session: &str) {
        let page = {
            let mut sessions = lock(&self.sessions);
            let entry = sessions.entry(session.to_string()).or_default();
            entry.closes += 1;
            entry.page.clone()
        };
        if let Some(page) = page {
            page.changed.send_replace(());
        }
    }

    /// Like [`Self::open`], but given up if the browser of `session` was asked to close
    /// after `ticket` was taken.
    pub async fn open_unless_closed(
        &self,
        session: &str,
        workspace: &Path,
        target: &PageUrl,
        by_user: bool,
        ticket: u64,
    ) -> Result<OpenResult, BrowserError> {
        let result = self
            .try_open(session, workspace, target, by_user, ticket, false)
            .await;
        // Only a load for a fresh page is ever left out.
        let result = result.and_then(|opened| opened.ok_or(BrowserError::Closed));
        self.report_failure(session, ticket, &result);
        result
    }

    /// Opens `target` for the user, but only if `session` has no page. Returns whether it
    /// did. Like [`Self::open_unless_closed`] otherwise.
    pub async fn open_first(
        &self,
        session: &str,
        workspace: &Path,
        target: &PageUrl,
        ticket: u64,
    ) -> Result<bool, BrowserError> {
        // Cheap, and starts no browser.
        if self.page(session).is_some() {
            return Ok(false);
        }
        let result = self
            .try_open(session, workspace, target, true, ticket, true)
            .await;
        self.report_failure(session, ticket, &result);
        result.map(|opened| opened.is_some())
    }

    fn report_failure<T>(&self, session: &str, ticket: u64, result: &Result<T, BrowserError>) {
        if let Err(err) = result
            && !matches!(err, BrowserError::TakenOver)
            && self.ticket(session) == ticket
        {
            self.status(session, BrowserPhase::Failed, Some(err.to_string()));
        }
    }

    async fn try_open(
        &self,
        session: &str,
        workspace: &Path,
        target: &PageUrl,
        by_user: bool,
        ticket: u64,
        first_only: bool,
    ) -> Result<Option<OpenResult>, BrowserError> {
        let closed = || self.ticket(session) != ticket;
        if closed() {
            return Err(BrowserError::Closed);
        }
        if !by_user && self.taken_over(session) {
            return Err(BrowserError::TakenOver);
        }
        self.options().check_target(target)?;
        let (browser, page, created) = self.open_page(session, workspace).await?;
        if closed() {
            // Closed while this started it.
            self.close(session).await;
            return Err(BrowserError::Closed);
        }
        // Someone else, such as the agent, made the page while this waited.
        if first_only && !created {
            return Ok(None);
        }
        let _turn = page.turn.lock().await;
        if closed() {
            return Err(BrowserError::Closed);
        }
        // Or navigated it before this got its turn.
        if first_only {
            let state = page.state();
            if state.pending.is_some() || state.loads > 0 || state.url != "about:blank" {
                return Ok(None);
            }
        }
        if !by_user {
            // The wait for the turn may have been long.
            if self.taken_over(session) {
                return Err(BrowserError::TakenOver);
            }
            lock(&self.sessions)
                .entry(session.to_string())
                .or_default()
                .approved
                .insert(target.origin.clone());
        }
        browser.touch();

        let url = target.url.as_str();
        if target.url.scheme() != "about" {
            if target.local {
                if browser.is_stuck() {
                    return Err(BrowserError::Refused(STUCK.to_string()));
                }
                if let Some(other) = browser.public_elsewhere(&page) {
                    return Err(BrowserError::Refused(format!(
                        "local pages stay closed while another session shows the public page \
                         {other}"
                    )));
                }
                if page.state().public() {
                    tokio::select! {
                        biased;
                        () = self.closed_since(&page, session, ticket) => {
                            return Err(BrowserError::Closed);
                        }
                        left = leave_public_page(&page) => left?,
                    }
                    // The user may have taken control meanwhile.
                    if !by_user && self.taken_over(session) {
                        return Err(BrowserError::TakenOver);
                    }
                }
            } else {
                page.update(|state| {
                    state.pending = Some(url.to_string());
                    state.pending_request = None;
                });
            }
        }
        browser.update_gate();
        self.status(session, BrowserPhase::Loading, None);
        let loading = tokio::select! {
            biased;
            () = self.closed_since(&page, session, ticket) => return Err(BrowserError::Closed),
            loading = self.navigate(&browser, &page, url, by_user) => loading?,
        };

        let info = browser
            .client
            .call(
                None,
                "Target.getTargetInfo",
                json!({ "targetId": page.target }),
            )
            .await?;
        let title = info
            .pointer("/targetInfo/title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let (url, title, errors) = page.update(|state| {
            state.title = title;
            let errors = if browser.attach_errors {
                state.log.take_new_errors(ATTACHED_ERRORS)
            } else {
                Vec::new()
            };
            (
                display_url(&state.url),
                redact_secrets(&state.title),
                errors,
            )
        });
        browser.touch();
        let phase = if loading {
            BrowserPhase::Loading
        } else {
            BrowserPhase::Ready
        };
        self.status(session, phase, None);
        Ok(Some(OpenResult {
            url,
            title,
            loading,
            errors,
        }))
    }

    /// Ends when the browser of `session` is asked to close.
    async fn closed_since(&self, page: &Page, session: &str, ticket: u64) {
        let mut changed = page.changed.subscribe();
        while self.ticket(session) == ticket {
            if changed.changed().await.is_err() {
                return;
            }
        }
    }

    /// Navigates and waits for the load. Returns whether the page is still loading.
    async fn navigate(
        &self,
        browser: &Browser,
        page: &Page,
        url: &str,
        by_user: bool,
    ) -> Result<bool, BrowserError> {
        let mut changed = page.changed.subscribe();
        let loads = page.update(|state| {
            state.blocked = None;
            state.navigation_by_user = by_user;
            state.loads
        });
        let deadline = Instant::now() + LOAD_WAIT;
        let loaded = timeout_at(deadline, async {
            match page.call("Page.navigate", json!({ "url": url })).await {
                Ok(reply) => {
                    if let Some(error) = reply.get("errorText").and_then(Value::as_str)
                        && !error.is_empty()
                    {
                        return Err(BrowserError::Refused(format!(
                            "the page could not be loaded: {error}"
                        )));
                    }
                    if reply.get("loaderId").is_none() {
                        // A move inside the same document loads nothing.
                        page.update(|state| {
                            state.url = url.to_string();
                            state.pending = None;
                        });
                        return Ok(());
                    }
                }
                Err(BrowserError::Timeout) => {}
                Err(err) => return Err(err),
            }
            loop {
                {
                    let state = page.state();
                    if state.loads > loads || state.blocked.is_some() {
                        return Ok(());
                    }
                }
                if changed.changed().await.is_err() || browser.client.is_closed() {
                    return Err(BrowserError::Closed);
                }
            }
        })
        .await;
        browser.update_gate();
        if let Some(reason) = page.update(|state| state.blocked.take()) {
            return Err(BrowserError::Refused(reason));
        }
        match loaded {
            Ok(result) => result.map(|()| false),
            Err(_) => Ok(true),
        }
    }

    /// Runs an action of the agent on the page, which must still show `expected`.
    pub async fn act(
        &self,
        session: &str,
        expected: &Origin,
        action: PageAction,
    ) -> Result<ActionResult, BrowserError> {
        if self.taken_over(session) {
            return Err(BrowserError::TakenOver);
        }
        let page = self.page(session).ok_or_else(|| {
            BrowserError::Refused("no page is open; call browser_open first".to_string())
        })?;
        let browser = self.browser_of(&page).ok_or(BrowserError::Closed)?;
        let _turn = page.turn.lock().await;
        browser.touch();
        page.update(|state| state.navigation_by_user = false);
        let reports = matches!(action, PageAction::Click { .. } | PageAction::Type { .. });
        // A click is shown to whoever watches, until the page is another one or moves.
        let marks = matches!(action, PageAction::Click { .. } | PageAction::Scroll { .. });
        // The user's input waits for a started click or key press, and for nothing longer.
        let _input = if matches!(
            action,
            PageAction::Click { .. } | PageAction::Type { .. } | PageAction::Scroll { .. }
        ) {
            Some(page.input_turn.lock().await)
        } else {
            None
        };
        let mut result = page.act(expected, action).await?;
        if marks {
            let phase = page.state().phase.unwrap_or(BrowserPhase::Ready);
            self.status(session, phase, None);
        }
        browser.touch();
        if reports {
            page.update(|state| {
                if let Some(reason) = state.blocked.take() {
                    result.text = format!("{}; a navigation was blocked: {reason}", result.text);
                }
                if browser.attach_errors {
                    result.errors = state.log.take_new_errors(ATTACHED_ERRORS);
                }
            });
        }
        Ok(result)
    }

    /// The workspace and the running browser that hold `page`.
    fn home_of(&self, page: &Page) -> Option<(Arc<Workspace>, Arc<Browser>)> {
        self.workspaces().into_iter().find_map(|workspace| {
            let browser = lock(&workspace.running).clone()?;
            let holds = lock(&browser.pages)
                .get(&page.cdp_session)
                .is_some_and(|own| std::ptr::eq(Arc::as_ptr(own), page));
            holds.then_some((workspace, browser))
        })
    }

    fn browser_of(&self, page: &Page) -> Option<Arc<Browser>> {
        self.home_of(page).map(|(_, browser)| browser)
    }

    /// Whether `input` may go to the page of `session`. Deliberate input takes control first, so
    /// no action of the agent starts after it. Moving or releasing the pointer never does.
    pub async fn claim_for_input(&self, session: &str, input: &BrowserInput) -> bool {
        if matches!(input, BrowserInput::Reload) || self.taken_over(session) {
            return true;
        }
        let passive = matches!(
            input,
            BrowserInput::Mouse {
                kind: BrowserMouseKind::Move | BrowserMouseKind::Up,
                ..
            }
        );
        if passive || self.page(session).is_none() {
            return false;
        }
        self.set_takeover(session, true).await.is_ok()
    }

    /// Passes input of the user to the page. The user must have control, except to reload:
    /// that loads nothing that opening the address again would not.
    pub async fn user_input(&self, session: &str, input: BrowserInput) -> Result<(), BrowserError> {
        let reload = matches!(input, BrowserInput::Reload);
        if !reload && !self.taken_over(session) {
            return Err(BrowserError::Refused(
                "take control of the browser first".to_string(),
            ));
        }
        let page = self
            .page(session)
            .ok_or_else(|| BrowserError::Refused("no page is open".to_string()))?;
        let browser = self.browser_of(&page).ok_or(BrowserError::Closed)?;
        // A reload without control waits for the action of the agent.
        let _agent = match reload && !self.taken_over(session) {
            true => Some(page.turn.lock().await),
            false => None,
        };
        let _turn = page.input_turn.lock().await;
        browser.touch();
        if !reload && !self.taken_over(session) {
            return Err(BrowserError::Refused(
                "take control of the browser first".to_string(),
            ));
        }
        match input {
            BrowserInput::Back => self.move_in_history(&browser, &page, -1).await,
            BrowserInput::Forward => self.move_in_history(&browser, &page, 1).await,
            BrowserInput::Reload => {
                page.update(|state| {
                    state.blocked = None;
                    state.navigation_by_user = true;
                });
                page.call("Page.reload", json!({})).await.map(|_| ())
            }
            input => page.input(input).await,
        }
    }

    async fn move_in_history(
        &self,
        browser: &Browser,
        page: &Page,
        step: i64,
    ) -> Result<(), BrowserError> {
        let history = page.call("Page.getNavigationHistory", json!({})).await?;
        let index = history
            .get("currentIndex")
            .and_then(Value::as_i64)
            .unwrap_or_default()
            + step;
        let Some(entry) = usize::try_from(index)
            .ok()
            .and_then(|index| history.get("entries")?.get(index))
        else {
            return Ok(());
        };
        let url = entry.get("url").and_then(Value::as_str).unwrap_or_default();
        let target = parse_page_url(url)?;
        self.options().check_target(&target)?;
        // A document from the history may come back without a request.
        if is_public(url) {
            page.update(|state| {
                state.pending = Some(url.to_string());
                state.pending_request = None;
            });
            browser.update_gate();
        }
        page.call(
            "Page.navigateToHistoryEntry",
            json!({ "entryId": entry.get("id") }),
        )
        .await?;
        Ok(())
    }

    /// Gives control of the page to the user, or back to the agent.
    pub async fn set_takeover(&self, session: &str, take: bool) -> Result<(), BrowserError> {
        let page = {
            let mut sessions = lock(&self.sessions);
            let entry = sessions.entry(session.to_string()).or_default();
            entry.taken_over.store(take, Ordering::SeqCst);
            entry.page.clone()
        };
        if let Some(page) = &page {
            // References from before are not valid any more.
            page.update(|state| {
                state.refs.clear();
                state.click = None;
            });
            if let Some(browser) = self.browser_of(page) {
                browser.touch();
            }
        }
        let phase = if page.is_some() {
            BrowserPhase::Ready
        } else {
            BrowserPhase::Closed
        };
        self.status(session, phase, None);
        Ok(())
    }

    /// Starts or stops the live frames of the page of `session`.
    pub async fn watch(&self, session: &str, watch: bool) {
        let page = {
            let mut sessions = lock(&self.sessions);
            let entry = sessions.entry(session.to_string()).or_default();
            entry.watched = watch;
            entry.page.clone()
        };
        let Some(page) = page else { return };
        let Some(browser) = self.browser_of(&page) else {
            return;
        };
        browser.touch();
        self.sync_screencast(&page).await;
        if watch {
            self.status(session, BrowserPhase::Ready, None);
        }
    }

    /// Closes the page of `session`, and its browser with the last page.
    pub async fn close(&self, session: &str) {
        // Closing ends the control of the user.
        if let Some(session) = lock(&self.sessions).get(session) {
            session.taken_over.store(false, Ordering::SeqCst);
        }
        let Some(page) = self.page(session) else {
            return;
        };
        let Some((workspace, _)) = self.home_of(&page) else {
            return;
        };
        let _turn = workspace.lifecycle.lock().await;
        let Some(browser) = lock(&workspace.running).clone() else {
            return;
        };
        // It may have ended while this waited, and the other pages are not ours.
        if !lock(&browser.pages)
            .get(&page.cdp_session)
            .is_some_and(|own| Arc::ptr_eq(own, &page))
        {
            return;
        }
        self.forget_page(&page, "the browser was closed");
        let last = lock(&browser.pages).len() <= 1;
        if last {
            lock(&workspace.running).take();
            lock(&browser.pages).clear();
            shut_down(browser).await;
            return;
        }
        // The gate stays closed until the page is gone.
        *lock(&browser.closing) += 1;
        lock(&browser.leaving).insert(page.cdp_session.clone());
        lock(&browser.pages).remove(&page.cdp_session);
        if browser.close_page(&page).await {
            browser.page_left().await;
        }
        self.report_stuck(&browser);
    }

    /// Removes a page that ended by itself. The gate stays closed until its service workers
    /// are stopped, and the browser ends with its last page.
    fn page_ended(&self, browser: &Arc<Browser>, page: &Arc<Page>, message: &str, crashed: bool) {
        *lock(&browser.closing) += 1;
        if crashed {
            lock(&browser.leaving).insert(page.cdp_session.clone());
        }
        lock(&browser.pages).remove(&page.cdp_session);
        browser.update_gate();
        self.forget_page(page, message);
        let manager = self.weak.clone();
        let browser = Arc::clone(browser);
        let page = Arc::clone(page);
        tokio::spawn(async move {
            let gone = !crashed || browser.close_page(&page).await;
            let Some(manager) = manager.upgrade() else {
                return;
            };
            let home = manager.workspaces().into_iter().find(|workspace| {
                lock(&workspace.running)
                    .as_ref()
                    .is_some_and(|own| Arc::ptr_eq(own, &browser))
            });
            let Some(workspace) = home else { return };
            let _turn = workspace.lifecycle.lock().await;
            if !browser.pages().is_empty() {
                if gone {
                    browser.page_left().await;
                }
                manager.report_stuck(&browser);
                return;
            }
            let running = {
                let mut running = lock(&workspace.running);
                let same = running
                    .as_ref()
                    .is_some_and(|own| Arc::ptr_eq(own, &browser));
                same.then(|| running.take()).flatten()
            };
            if let Some(browser) = running {
                shut_down(browser).await;
            }
        });
    }

    pub async fn close_all(&self) {
        for workspace in self.workspaces() {
            let _turn = workspace.lifecycle.lock().await;
            let Some(browser) = lock(&workspace.running).take() else {
                continue;
            };
            for page in browser.pages() {
                self.forget_page(&page, "the browser was closed");
            }
            shut_down(browser).await;
        }
    }

    /// Detaches `page` from its session and reports it as closed.
    fn forget_page(&self, page: &Arc<Page>, message: &str) {
        {
            let mut sessions = lock(&self.sessions);
            let Some(session) = sessions.get_mut(&page.session) else {
                return;
            };
            if !session
                .page
                .as_ref()
                .is_some_and(|own| Arc::ptr_eq(own, page))
            {
                return;
            }
            session.page = None;
        }
        self.emit(PageEvent::Status {
            session_id: page.session.clone(),
            phase: BrowserPhase::Closed,
            url: String::new(),
            title: String::new(),
            taken_over: self.taken_over(&page.session),
            message: Some(message.to_string()),
            click: None,
        });
    }

    /// Removes a browser whose pipes closed. Needs no turn: the event loop calls it.
    fn browser_died(&self, browser: &Arc<Browser>) {
        let owned = self.workspaces().iter().any(|workspace| {
            let mut running = lock(&workspace.running);
            let same = running
                .as_ref()
                .is_some_and(|own| Arc::ptr_eq(own, browser));
            if same {
                running.take();
            }
            same
        });
        if !owned {
            return;
        }
        for page in browser.pages() {
            self.forget_page(&page, "the browser stopped");
        }
        if let Some(mut process) = lock(&browser.process).take() {
            process.kill_tree();
        }
    }

    /// Deletes the profile of the workspace and returns its size. Refused while the browser
    /// runs.
    pub async fn clear_profile(&self, workspace: &Path) -> Result<u64, BrowserError> {
        let key = canonical(workspace);
        let entry = self.workspace(&key);
        let _turn = entry.lifecycle.lock().await;
        if lock(&entry.running).is_some() {
            return Err(BrowserError::Refused(
                "close the browser before its profile is deleted".to_string(),
            ));
        }
        let browser_dir = self.state_dir.join("browser");
        let profile = self.profile_root(&key).join("profile");
        tokio::task::spawn_blocking(move || delete_profile(&browser_dir, &profile))
            .await
            .map_err(|err| BrowserError::Refused(err.to_string()))?
    }

    pub fn profile_bytes(&self, workspace: &Path) -> Option<u64> {
        let profile = self.profile_root(&canonical(workspace)).join("profile");
        // A link in its place is not the profile.
        std::fs::symlink_metadata(&profile)
            .is_ok_and(|meta| meta.is_dir())
            .then(|| directory_bytes(&profile))
    }

    fn handle_event(&self, browser: &Arc<Browser>, event: CdpEvent) {
        let params = event.params;
        let text = |key: &str| {
            params
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        match event.method.as_str() {
            "Target.attachedToTarget" => return self.attached(browser, &params),
            "Target.detachedFromTarget" => {
                if lock(&browser.leaving).remove(&text("sessionId")) {
                    browser.attached_changed.send_replace(());
                }
                let page = lock(&browser.pages).get(&text("sessionId")).cloned();
                if let Some(page) = page {
                    self.page_ended(browser, &page, "the page was closed", false);
                }
                return;
            }
            _ => {}
        }
        let Some(page) = event
            .session
            .and_then(|session| lock(&browser.pages).get(&session).cloned())
        else {
            return;
        };
        match event.method.as_str() {
            "Fetch.requestPaused" => self.paused(browser, &page, &params),
            "Runtime.executionContextCreated" => {
                let part = |pointer: &str| params.pointer(pointer).and_then(Value::as_str);
                if params.pointer("/context/auxData/isDefault") == Some(&Value::Bool(true))
                    && part("/context/auxData/frameId") == page.main_frame.get().map(String::as_str)
                    && let Some(id) = part("/context/uniqueId")
                {
                    let origin = part("/context/origin").unwrap_or_default().to_string();
                    page.update(|state| state.context = Some((id.to_string(), origin)));
                }
            }
            "Page.frameNavigated" => {
                let Some(frame) = params.get("frame") else {
                    return;
                };
                if frame.get("parentId").is_some() {
                    return;
                }
                let part = |key: &str| frame.get(key).and_then(Value::as_str).unwrap_or_default();
                let url = format!("{}{}", part("url"), part("urlFragment"));
                self.committed(browser, &page, url);
            }
            "Page.navigatedWithinDocument" => {
                if page.main_frame.get() == Some(&text("frameId")) {
                    page.update(|state| state.url = text("url"));
                    self.status(&page.session, BrowserPhase::Ready, None);
                }
            }
            "Page.loadEventFired" => {
                page.update(|state| {
                    state.loads += 1;
                    state.navigation_by_user = false;
                });
                self.loaded(browser, &page);
            }
            "Page.javascriptDialogOpening" => {
                // Leaving is what was asked for; every other dialog is dismissed.
                let accept = text("type") == "beforeunload";
                page.send("Page.handleJavaScriptDialog", json!({ "accept": accept }));
            }
            "Page.screencastFrame" => self.frame(&page, &params),
            "Inspector.targetCrashed" => {
                self.page_ended(browser, &page, "the page crashed", true);
            }
            "Network.requestWillBeSent" => {
                let url = params
                    .pointer("/request/url")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let mut state = page.state();
                if state.requests.len() >= MAX_TRACKED_REQUESTS {
                    state.requests.clear();
                }
                state.requests.insert(text("requestId"), display_url(url));
            }
            method => {
                if method == "Network.loadingFailed" {
                    self.request_failed(browser, &page, &text("requestId"));
                }
                let Some((kind, level, message, mut url, status)) = from_cdp(method, &params)
                else {
                    return;
                };
                let entry = {
                    let mut state = page.state();
                    if url.is_empty() && kind == BrowserLogKind::Request {
                        url = state
                            .requests
                            .remove(&text("requestId"))
                            .unwrap_or_default();
                    }
                    state.log.push(kind, &level, &message, &url, status)
                };
                self.emit(PageEvent::Log {
                    session_id: page.session.clone(),
                    entry,
                });
            }
        }
    }

    /// A target waits for us. Popups are closed before they load anything.
    fn attached(&self, browser: &Arc<Browser>, params: &Value) {
        if params.get("waitingForDebugger") != Some(&Value::Bool(true)) {
            return;
        }
        let part = |pointer: &str| {
            params
                .pointer(pointer)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let session = part("/sessionId");
        if part("/targetInfo/type") != "page" {
            let client = browser.client.clone();
            tokio::spawn(async move {
                let resume = "Runtime.runIfWaitingForDebugger";
                if let Err(err) = client.call(Some(&session), resume, json!({})).await {
                    tracing::debug!(error = %err, "could not resume a browser worker");
                }
            });
            return;
        }
        let target = part("/targetInfo/targetId");
        let wanted = {
            let mut attached = lock(&browser.attached);
            let wanted = attached.creating > 0 && params.pointer("/targetInfo/openerId").is_none();
            if wanted {
                attached.by_target.insert(target.clone(), session);
            }
            wanted
        };
        if wanted {
            browser.attached_changed.send_replace(());
        } else {
            browser.send("Target.closeTarget", json!({ "targetId": target }));
        }
    }

    /// Decides about a paused top-level request.
    fn paused(&self, browser: &Arc<Browser>, page: &Arc<Page>, params: &Value) {
        let request = params.get("requestId").cloned().unwrap_or_default();
        let url = params
            .pointer("/request/url")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let frame = params.get("frameId").and_then(Value::as_str);
        if page
            .main_frame
            .get()
            .is_some_and(|main| frame != Some(main))
        {
            // A frame inside the page. The proxy checks its connections.
            page.send("Fetch.continueRequest", json!({ "requestId": request }));
            return;
        }
        let (current, by_user) = {
            let state = page.state();
            // A redirect comes from the address of the hop before it.
            let current = match &state.pending {
                Some(pending) if params.get("redirectedRequestId").is_some() => pending.clone(),
                _ => state.url.clone(),
            };
            (current, state.navigation_by_user)
        };
        let user_control = by_user || page.taken_over.load(Ordering::SeqCst);
        let approved = |origin: &Origin| self.is_approved(&page.session, origin);
        let from = parse_page_url(&current).ok();
        let next = parse_page_url(url).ok();
        let refusal = match decide_hop(from.as_ref(), url, &approved, user_control) {
            Hop::Refuse(reason) => Some(reason),
            // A public document with an address that the rules cannot read.
            _ if from.is_none() && is_public(&current) && !is_public(url) => {
                Some("public page cannot navigate to a local address".to_string())
            }
            Hop::Continue | Hop::CloseGateFirst => next.and_then(|next| {
                self.options()
                    .check_target(&next)
                    .err()
                    .map(|err| err.to_string())
            }),
        };
        match refusal {
            None => {
                let network_id = params.get("networkId").and_then(Value::as_str);
                page.update(|state| {
                    state.pending = Some(url.to_string());
                    state.pending_request = network_id.map(str::to_string);
                });
                browser.update_gate();
                page.send("Fetch.continueRequest", json!({ "requestId": request }));
            }
            Some(reason) => {
                let entry = page.update(|state| {
                    state.blocked = Some(reason.clone());
                    state
                        .log
                        .push(BrowserLogKind::Request, "error", &reason, url, None)
                });
                page.send(
                    "Fetch.failRequest",
                    json!({ "requestId": request, "errorReason": "BlockedByClient" }),
                );
                self.emit(PageEvent::Log {
                    session_id: page.session.clone(),
                    entry,
                });
                self.status(&page.session, BrowserPhase::Ready, Some(reason));
            }
        }
    }

    /// A request ended without an answer. If it was the one for the next document, as for a
    /// download, the page stays where it is.
    fn request_failed(&self, browser: &Browser, page: &Page, request: &str) {
        let stays = page.update(|state| {
            let stays = !request.is_empty() && state.pending_request.as_deref() == Some(request);
            if stays {
                state.pending = None;
                state.pending_request = None;
            }
            stays
        });
        if stays {
            browser.update_gate();
        }
    }

    /// The page shows a new document.
    fn committed(&self, browser: &Arc<Browser>, page: &Arc<Page>, url: String) {
        let local_now = !is_public(&url);
        let crossed = page.update(|state| {
            let crossed = is_public(&state.url) != !local_now;
            // Whoever may read this origin may not know what another one logged.
            if origin_of(&state.url) != origin_of(&url) {
                state.log.start_origin(&url);
                let document = state.pending_request.take();
                state
                    .requests
                    .retain(|request, _| Some(request) == document.as_ref());
            }
            state.url = url;
            state.pending = None;
            state.pending_request = None;
            state.title.clear();
            state.refs.clear();
            state.click = None;
            state.sealing += u32::from(crossed);
            crossed
        });
        browser.update_gate();
        if crossed {
            let manager = self.weak.clone();
            let browser = Arc::downgrade(browser);
            let page = Arc::clone(page);
            tokio::spawn(async move {
                // Without history, no document of the other kind comes back unrequested.
                if let Err(err) = page.call("Page.resetNavigationHistory", json!({})).await {
                    tracing::warn!(error = %err, "could not reset the browser history");
                }
                // Otherwise the page keeps counting as public.
                if local_now && let Err(err) = stop_workers(&page).await {
                    tracing::warn!(error = %err, "could not stop service workers");
                    page.update(|state| state.unsealed = true);
                    if let (Some(manager), Some(browser)) = (manager.upgrade(), browser.upgrade()) {
                        manager.report_stuck(&browser);
                    }
                    return;
                }
                page.update(|state| state.sealing -= 1);
                if let Some(browser) = browser.upgrade() {
                    browser.update_gate();
                    page.changed.send_replace(());
                }
            });
        }
        self.status(&page.session, BrowserPhase::Loading, None);
    }

    /// Reports the loaded page with its title.
    fn loaded(&self, browser: &Arc<Browser>, page: &Arc<Page>) {
        let manager = self.weak.clone();
        let client = browser.client.clone();
        let page = Arc::clone(page);
        let address = page.state().url.clone();
        tokio::spawn(async move {
            let params = json!({ "targetId": page.target });
            if let Ok(info) = client.call(None, "Target.getTargetInfo", params).await
                && let Some(title) = info.pointer("/targetInfo/title").and_then(Value::as_str)
            {
                page.update(|state| state.title = title.to_string());
            }
            if let Some(manager) = manager.upgrade() {
                manager.visited(&page, &address);
                manager.status(&page.session, BrowserPhase::Ready, None);
            }
        });
    }

    /// Reports a loaded page for the history. A temporary profile leaves no trace.
    fn visited(&self, page: &Page, address: &str) {
        let (url, title) = {
            let state = page.state();
            (state.url.clone(), state.title.clone())
        };
        if url != address {
            return; // another page by now; its own load reports it
        }
        let workspace = lock(&self.workspaces).iter().find_map(|(key, workspace)| {
            let browser = lock(&workspace.running).clone()?;
            let holds = lock(&browser.pages)
                .get(&page.cdp_session)
                .is_some_and(|own| std::ptr::eq(Arc::as_ptr(own), page));
            (holds && browser.ephemeral.is_none()).then(|| key.clone())
        });
        if let Some(workspace) = workspace {
            self.emit(PageEvent::Visit {
                workspace,
                url,
                title,
            });
        }
    }

    /// The name under which `workspace` is kept apart from others, as [`PageEvent::Visit`]
    /// reports it.
    #[must_use]
    pub fn workspace_key(workspace: &Path) -> PathBuf {
        canonical(workspace)
    }

    fn frame(&self, page: &Page, params: &Value) {
        // Every frame is acknowledged, also a dropped one, or no more frames arrive.
        let _ = page
            .acks
            .send(params.get("sessionId").cloned().unwrap_or_default());
        let watched = self.watched(&page.session);
        let Some(data) = params.get("data").and_then(Value::as_str) else {
            return;
        };
        if !watched || data.len() / 4 * 3 > MAX_FRAME_BYTES {
            return;
        }
        let size = |key: &str| {
            params
                .pointer(key)
                .and_then(Value::as_f64)
                .map_or(0, |size| size as u32)
        };
        self.emit(PageEvent::Frame {
            session_id: page.session.clone(),
            frame_seq: page.frames.fetch_add(1, Ordering::Relaxed) + 1,
            width: size("/metadata/deviceWidth"),
            height: size("/metadata/deviceHeight"),
            jpeg_base64: data.to_string(),
        });
    }

    /// A frame that the client dropped was never acknowledged, and the browser stops after
    /// a few of those. A new screencast starts over.
    fn restart_screencasts(&self, browser: &Browser) {
        for page in browser.pages() {
            if !self.watched(&page.session) {
                continue;
            }
            let manager = self.weak.clone();
            tokio::spawn(async move {
                if let Some(manager) = manager.upgrade() {
                    manager.sync_screencast(&page).await;
                }
            });
        }
    }
}

async fn read_events(
    manager: Weak<BrowserManager>,
    browser: Weak<Browser>,
    mut events: mpsc::Receiver<CdpEvent>,
) {
    while let Some(event) = events.recv().await {
        let (Some(manager), Some(browser)) = (manager.upgrade(), browser.upgrade()) else {
            return;
        };
        manager.handle_event(&browser, event);
        let dropped = browser.client.dropped_events();
        if events.is_empty() && browser.seen_drops.swap(dropped, Ordering::Relaxed) != dropped {
            manager.restart_screencasts(&browser);
        }
    }
    if let (Some(manager), Some(browser)) = (manager.upgrade(), browser.upgrade()) {
        browser.attached_changed.send_replace(());
        for page in browser.pages() {
            page.changed.send_replace(());
        }
        manager.browser_died(&browser);
    }
}

/// Closes the browser after ten minutes without a command or a watcher.
async fn close_when_idle(manager: Weak<BrowserManager>, key: PathBuf, browser: Weak<Browser>) {
    loop {
        let Some(deadline) = browser
            .upgrade()
            .map(|browser| *lock(&browser.last_used) + IDLE_CLOSE)
        else {
            return;
        };
        sleep_until(deadline).await;
        let (Some(manager), Some(browser)) = (manager.upgrade(), browser.upgrade()) else {
            return;
        };
        let watched = browser
            .pages()
            .iter()
            .any(|page| manager.watched(&page.session));
        if watched {
            browser.touch();
        }
        if lock(&browser.last_used).elapsed() < IDLE_CLOSE {
            continue;
        }
        let workspace = manager.workspace(&key);
        let _turn = workspace.lifecycle.lock().await;
        {
            let mut running = lock(&workspace.running);
            if !running
                .as_ref()
                .is_some_and(|own| Arc::ptr_eq(own, &browser))
            {
                return;
            }
            if lock(&browser.last_used).elapsed() < IDLE_CLOSE {
                continue;
            }
            running.take();
        }
        for page in browser.pages() {
            manager.forget_page(&page, "the browser was closed after 10 idle minutes");
        }
        shut_down(browser).await;
        return;
    }
}

/// Asks the browser to exit, and ends its processes if it does not.
async fn shut_down(browser: Arc<Browser>) {
    if let Err(err) = browser.client.call(None, "Browser.close", json!({})).await {
        tracing::debug!(error = %err, "the browser did not confirm its end");
    }
    let process = lock(&browser.process).take();
    if let Some(mut process) = process {
        if timeout(EXIT_WAIT, process.wait()).await.is_err() {
            process.kill_tree();
            let _ = timeout(EXIT_WAIT, process.wait()).await;
        }
    }
    if let Some(profile) = &browser.ephemeral {
        let path = profile.0.clone();
        // Failures are reported when the browser is dropped and tries again.
        let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(path)).await;
    }
}

/// Leaves a public page for a blank one, and waits until the page is clean.
async fn leave_public_page(page: &Page) -> Result<(), BrowserError> {
    let mut changed = page.changed.subscribe();
    page.update(|state| state.navigation_by_user = false);
    page.call("Page.navigate", json!({ "url": "about:blank" }))
        .await?;
    timeout(STEP_WAIT, async {
        loop {
            {
                let state = page.state();
                if !state.public() {
                    return Ok(());
                }
            }
            if changed.changed().await.is_err() || page.client.is_closed() {
                return Err(BrowserError::Closed);
            }
        }
    })
    .await
    .map_err(|_| BrowserError::Timeout)?
}

/// Ends the service workers, which live on after their page and could reach local servers
/// once the gate opens.
async fn stop_workers(page: &Page) -> Result<(), BrowserError> {
    for method in ["ServiceWorker.enable", "ServiceWorker.stopAllWorkers"] {
        page.call(method, json!({})).await?;
    }
    Ok(())
}

async fn start_screencast(page: &Page) {
    let (width, height) = page.viewport().picture_limit();
    let params = json!({ "format": "jpeg", "quality": 60, "maxWidth": width,
                         "maxHeight": height, "everyNthFrame": 1 });
    if let Err(err) = page.call("Page.startScreencast", params).await {
        tracing::warn!(error = %err, "could not start the screencast");
    }
}

/// Acknowledges frames, at least 80 ms apart, which limits the frame rate.
async fn acknowledge(
    client: CdpClient,
    session: String,
    mut frames: mpsc::UnboundedReceiver<Value>,
) {
    let mut last: Option<Instant> = None;
    while let Some(frame) = frames.recv().await {
        if let Some(last) = last {
            sleep_until(last + FRAME_INTERVAL).await;
        }
        last = Some(Instant::now());
        let params = json!({ "sessionId": frame });
        if let Err(err) = client
            .call(Some(&session), "Page.screencastFrameAck", params)
            .await
        {
            tracing::debug!(error = %err, "could not acknowledge a frame");
        }
    }
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// A name for a workspace that stays the same across runs (64-bit FNV-1a).
fn path_hash(path: &Path) -> String {
    let hash = path
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("{hash:016x}")
}

fn unique_name(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{}-{nanos}-{count}", std::process::id())
}

/// Size of the files below `dir`. Links are not followed.
fn directory_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.metadata() {
            Ok(meta) if meta.is_dir() => directory_bytes(&entry.path()),
            Ok(meta) if meta.is_file() => meta.len(),
            _ => 0,
        })
        .sum()
}

/// Deletes `profile`, which must lie below `browser_dir` without a link or junction on
/// the way there. Links inside it are removed and not followed.
fn delete_profile(browser_dir: &Path, profile: &Path) -> Result<u64, BrowserError> {
    let refused =
        |reason: &str| BrowserError::Refused(format!("the profile was not deleted: {reason}"));
    let inner = profile
        .strip_prefix(browser_dir)
        .map_err(|_| refused("it is outside the browser folder"))?;
    let mut path = browser_dir.to_path_buf();
    for part in std::iter::once(None).chain(inner.components().map(Some)) {
        if let Some(part) = part {
            path.push(part);
        }
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(refused("its folder is a link"));
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(err) => return Err(refused(&err.to_string())),
        }
    }
    let resolved = std::fs::canonicalize(profile).map_err(|err| refused(&err.to_string()))?;
    let root = std::fs::canonicalize(browser_dir).map_err(|err| refused(&err.to_string()))?;
    if !resolved.starts_with(&root) || resolved == root {
        return Err(refused("it is outside the browser folder"));
    }
    let bytes = directory_bytes(&resolved);
    std::fs::remove_dir_all(&resolved).map_err(|err| refused(&err.to_string()))?;
    Ok(bytes)
}
