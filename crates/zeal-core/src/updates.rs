//! Checking for new releases. The engine only checks and tells; `zeal update` installs.

use crate::config::{LiveConfig, UpdateChannel};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex, broadcast};
use tokio::time::Instant;
use tracing::warn;
use zeal_protocol::{EventEnvelope, ServerEvent, UpdateState};
use zeal_update::{GithubReleases, ReleaseKey, ReleaseSource, UpdateError, Version};

const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Time from the start of the daemon to its first check.
const FIRST_DELAY: Duration = Duration::from_secs(60);
const INTERVAL: Duration = Duration::from_secs(24 * 3600);
/// Time to the next check after one that failed.
const RETRY_INTERVAL: Duration = Duration::from_secs(3600);
/// How often the setting is read again, so that a change needs no restart.
const SETTING_INTERVAL: Duration = Duration::from_secs(60);
/// Longest time one check may take, however slowly the server answers.
const CHECK_TIMEOUT: Duration = Duration::from_secs(60);
const SELF_UPDATE: &str = "Run `zeal update`";
const STATE_FILE: &str = "update.json";
const MAX_STATE_BYTES: u64 = 4096;
/// Longest text of a check that is shown to the user.
const MAX_TEXT_CHARS: usize = 300;

/// Looks for a newer release.
pub trait UpdateCheck: Send + Sync {
    fn check<'a>(&'a self) -> Pin<Box<dyn Future<Output = UpdateOutcome> + Send + 'a>>;

    /// What the user does to install a newer version, as a sentence without its period.
    fn upgrade_step(&self) -> &str {
        SELF_UPDATE
    }
}

/// Result of an [`UpdateCheck`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    UpToDate,
    /// The newer version.
    Available(String),
    /// Why it is unknown, and that reason as text for the user.
    Unavailable(UpdateState, String),
}

/// The check of signed releases, which the `zeal` binary uses.
pub struct ReleaseCheck {
    source: Box<dyn ReleaseSource>,
    /// `None` in a build without a key, which then makes no request.
    key: Option<ReleaseKey>,
    /// Set when a package manager owns the program.
    managed_step: Option<&'static str>,
}

impl ReleaseCheck {
    #[must_use]
    pub fn new(source: impl ReleaseSource + 'static, key: Option<ReleaseKey>) -> Self {
        Self {
            source: Box::new(source),
            key,
            managed_step: None,
        }
    }

    /// For a program that a package manager installed, and so must upgrade.
    #[must_use]
    pub fn managed_by(mut self, upgrade_step: Option<&'static str>) -> Self {
        self.managed_step = upgrade_step;
        self
    }

    /// The published releases and the key built into this program.
    #[must_use]
    pub fn github() -> Self {
        Self::new(GithubReleases, ReleaseKey::embedded().ok())
    }
}

impl UpdateCheck for ReleaseCheck {
    fn upgrade_step(&self) -> &str {
        self.managed_step.unwrap_or(SELF_UPDATE)
    }

    fn check<'a>(&'a self) -> Pin<Box<dyn Future<Output = UpdateOutcome> + Send + 'a>> {
        Box::pin(async move {
            let Some(key) = &self.key else {
                return unavailable(&UpdateError::NoKey);
            };
            let current = match Version::parse(CURRENT_VERSION) {
                Ok(version) => version,
                Err(err) => {
                    return UpdateOutcome::Unavailable(UpdateState::Failed, err.to_string());
                }
            };
            match zeal_update::check(self.source.as_ref(), key, &current).await {
                Ok(None) => UpdateOutcome::UpToDate,
                Ok(Some((version, _))) => UpdateOutcome::Available(version.to_string()),
                Err(err) => unavailable(&err),
            }
        })
    }
}

fn unavailable(err: &UpdateError) -> UpdateOutcome {
    let state = match err {
        UpdateError::NoKey | UpdateError::NoPackage => UpdateState::Unsupported,
        UpdateError::NoRelease => UpdateState::NoRelease,
        UpdateError::Network(_) => UpdateState::Offline,
        _ => UpdateState::Failed,
    };
    UpdateOutcome::Unavailable(state, err.to_string())
}

/// The last result, kept so that restarts do not cause more requests.
#[derive(Debug, Serialize, Deserialize)]
struct Stored {
    checked_at: u64,
    current_version: String,
    #[serde(default)]
    latest_version: Option<String>,
    message: String,
    /// Only failures carry it, and they are never written.
    #[serde(skip)]
    failure: Option<UpdateState>,
}

impl Stored {
    fn event(&self) -> ServerEvent {
        ServerEvent::UpdateStatus {
            current_version: CURRENT_VERSION.to_string(),
            latest_version: self.latest_version.as_deref().map(clean),
            message: clean(&self.message),
            state: self.failure.unwrap_or(if self.latest_version.is_some() {
                UpdateState::Available
            } else {
                UpdateState::Current
            }),
        }
    }
}

/// Text that came from outside, made safe to show.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !is_direction_override(*c))
        .take(MAX_TEXT_CHARS)
        .collect()
}

fn is_direction_override(c: char) -> bool {
    matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn stored(outcome: UpdateOutcome, upgrade_step: &str) -> Stored {
    let mut failure = None;
    let (latest_version, message) = match outcome {
        UpdateOutcome::UpToDate => (None, format!("Zeal {CURRENT_VERSION} is up to date.")),
        UpdateOutcome::Available(version) => {
            let version = clean(&version);
            let message = format!("Zeal {version} is available. {upgrade_step}.");
            (Some(version), message)
        }
        UpdateOutcome::Unavailable(state, reason) => {
            failure = Some(state);
            (None, clean(&reason))
        }
    };
    Stored {
        checked_at: unix_now(),
        current_version: CURRENT_VERSION.to_string(),
        latest_version,
        message,
        failure,
    }
}

/// The update checks of one engine.
pub(crate) struct Updates {
    checker: Arc<dyn UpdateCheck>,
    file: PathBuf,
    /// Held while a check runs.
    running: Mutex<()>,
}

impl Updates {
    pub(crate) fn new(checker: Arc<dyn UpdateCheck>, state_dir: &Path) -> Self {
        Self {
            checker,
            file: state_dir.join(STATE_FILE),
            running: Mutex::new(()),
        }
    }

    /// Checks and stores the result. Returns it with the time to the next check. A failure is
    /// not stored: it says nothing about releases, and would hide a newer version that is
    /// already known.
    async fn check(&self) -> (ServerEvent, Duration) {
        let outcome = tokio::time::timeout(CHECK_TIMEOUT, self.checker.check())
            .await
            .unwrap_or_else(|_| {
                UpdateOutcome::Unavailable(
                    UpdateState::Offline,
                    "The update check timed out.".to_string(),
                )
            });
        let failed = matches!(outcome, UpdateOutcome::Unavailable(..));
        let result = stored(outcome, self.checker.upgrade_step());
        if failed {
            return (result.event(), RETRY_INTERVAL);
        }
        self.save(&result);
        (result.event(), INTERVAL)
    }

    /// Checks on request. `None` while a check is already running, whose result every
    /// client gets.
    pub(crate) async fn check_on_request(&self) -> Option<ServerEvent> {
        let _running = self.running.try_lock().ok()?;
        Some(self.check().await.0)
    }

    fn save(&self, result: &Stored) {
        let written = serde_json::to_vec(result)
            .map_err(std::io::Error::from)
            .and_then(|bytes| {
                let temp = self.file.with_extension("json.tmp");
                std::fs::write(&temp, bytes)?;
                std::fs::rename(&temp, &self.file)
            });
        if let Err(err) = written {
            warn!(error = %err, "failed to store the result of the update check");
        }
    }

    /// The stored result of this version and its age, if it is recent.
    fn recent(&self) -> Option<(ServerEvent, Duration)> {
        let mut text = String::new();
        std::fs::File::open(&self.file)
            .ok()?
            .take(MAX_STATE_BYTES)
            .read_to_string(&mut text)
            .ok()?;
        let result: Stored = serde_json::from_str(&text).ok()?;
        let age = Duration::from_secs(unix_now().checked_sub(result.checked_at)?);
        (result.current_version == CURRENT_VERSION && age < INTERVAL).then(|| (result.event(), age))
    }

    /// The stored result, if it is recent and names a newer version. Never checks.
    pub(crate) fn newer(&self) -> Option<ServerEvent> {
        self.recent().map(|(event, _)| event).filter(|event| {
            matches!(
                event,
                ServerEvent::UpdateStatus {
                    latest_version: Some(_),
                    ..
                }
            )
        })
    }

    /// Checks after a minute and then daily, while the setting asks for it. Never returns.
    pub(crate) async fn run(&self, config: &LiveConfig, tx: &broadcast::Sender<EventEnvelope>) {
        tokio::time::sleep(FIRST_DELAY).await;
        let mut due: Option<Instant> = None;
        loop {
            let wanted = config.current().updates.channel == UpdateChannel::Stable;
            if wanted && due.is_none_or(|due| Instant::now() >= due) {
                let cached = if due.is_none() { self.recent() } else { None };
                let (event, wait) = match cached {
                    Some((event, age)) => (event, INTERVAL.saturating_sub(age)),
                    None => {
                        let _running = self.running.lock().await;
                        self.check().await
                    }
                };
                publish(tx, event);
                due = Some(Instant::now() + wait);
            }
            tokio::time::sleep(SETTING_INTERVAL).await;
        }
    }
}

/// Tells every client that may see it.
pub(crate) fn publish(tx: &broadcast::Sender<EventEnvelope>, event: ServerEvent) {
    let _ = tx.send(EventEnvelope {
        session_id: String::new(),
        seq: 0,
        event,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BackendRegistry, CoreEngine, EventStore, InProcessClient, ZealConfig};
    use tempfile::TempDir;
    use tokio::sync::mpsc;
    use tokio::time::timeout;
    use zeal_protocol::{BackendKind, ClientCommand};

    /// Longer than anything the tests wait for, on the paused clock.
    const LONG: Duration = Duration::from_secs(10 * 24 * 3600);

    struct Counting {
        calls: mpsc::UnboundedSender<Instant>,
        outcome: UpdateOutcome,
    }

    impl UpdateCheck for Counting {
        fn check<'a>(&'a self) -> Pin<Box<dyn Future<Output = UpdateOutcome> + Send + 'a>> {
            let _ = self.calls.send(Instant::now());
            Box::pin(async move { self.outcome.clone() })
        }
    }

    fn engine(
        dir: &TempDir,
        channel: UpdateChannel,
        outcome: UpdateOutcome,
    ) -> (Arc<CoreEngine>, mpsc::UnboundedReceiver<Instant>) {
        let mut config = ZealConfig::default();
        config.updates.channel = channel;
        let (calls, seen) = mpsc::unbounded_channel();
        let engine = CoreEngine::with_backends(
            EventStore::open(&dir.path().join("zeal.db")).expect("store"),
            config,
            dir.path().to_path_buf(),
            BackendRegistry::echo_only(),
            BackendKind::Echo,
        )
        .with_extensions(
            dir.path().to_path_buf(),
            Arc::new(zeal_llm::InMemorySecretStore::new()),
        )
        .with_updates(Arc::new(Counting { calls, outcome }));
        (Arc::new(engine), seen)
    }

    async fn next_status(
        events: &mut broadcast::Receiver<EventEnvelope>,
    ) -> (Option<String>, String) {
        let envelope = timeout(LONG, events.recv())
            .await
            .expect("in time")
            .expect("open");
        let ServerEvent::UpdateStatus {
            latest_version,
            message,
            ..
        } = envelope.event
        else {
            panic!("expected an update status, got {envelope:?}");
        };
        (latest_version, message)
    }

    #[tokio::test(start_paused = true)]
    async fn off_makes_no_request() {
        let dir = TempDir::new().expect("tempdir");
        let (engine, mut calls) = engine(&dir, UpdateChannel::Off, UpdateOutcome::UpToDate);
        assert!(timeout(LONG, engine.run_update_checks()).await.is_err());
        assert!(calls.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn stable_checks_after_60_seconds_and_then_daily() {
        let dir = TempDir::new().expect("tempdir");
        let (engine, mut calls) = engine(&dir, UpdateChannel::Stable, UpdateOutcome::UpToDate);
        let start = Instant::now();
        let task = tokio::spawn(async move { engine.run_update_checks().await });
        let mut at = Vec::new();
        for _ in 0..3 {
            at.push(
                timeout(LONG, calls.recv())
                    .await
                    .expect("in time")
                    .expect("call")
                    - start,
            );
        }
        let day = 24 * 3600;
        assert_eq!(at, [60, 60 + day, 60 + 2 * day].map(Duration::from_secs));
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn the_last_result_survives_a_restart() {
        let dir = TempDir::new().expect("tempdir");
        let available = UpdateOutcome::Available("9.9.9".to_string());

        let (first, mut calls) = engine(&dir, UpdateChannel::Stable, available.clone());
        let mut events = first.subscribe_broadcast();
        let task = tokio::spawn(async move { first.run_update_checks().await });
        let told = next_status(&mut events).await;
        assert_eq!(told.0.as_deref(), Some("9.9.9"));
        assert_eq!(told.1, "Zeal 9.9.9 is available. Run `zeal update`.");
        assert!(calls.try_recv().is_ok());
        task.abort();
        assert!(dir.path().join(STATE_FILE).is_file());

        let (second, mut calls) = engine(&dir, UpdateChannel::Stable, UpdateOutcome::UpToDate);
        let mut events = second.subscribe_broadcast();
        let task = tokio::spawn(async move { second.run_update_checks().await });
        assert_eq!(next_status(&mut events).await, told);
        assert!(calls.try_recv().is_err(), "the stored result was enough");
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_check_is_repeated_after_an_hour() {
        let dir = TempDir::new().expect("tempdir");
        let failed = UpdateOutcome::Unavailable(UpdateState::Offline, "offline".to_string());
        let (engine, mut calls) = engine(&dir, UpdateChannel::Stable, failed);
        let start = Instant::now();
        let task = tokio::spawn(async move { engine.run_update_checks().await });
        for expected in [60, 60 + 3600, 60 + 2 * 3600] {
            let at = timeout(LONG, calls.recv())
                .await
                .expect("in time")
                .expect("call");
            assert_eq!(at - start, Duration::from_secs(expected));
        }
        task.abort();
        // It says nothing about releases, so the next start checks again.
        assert!(!dir.path().join(STATE_FILE).exists());
    }

    #[tokio::test]
    async fn a_failed_check_does_not_hide_a_known_newer_version() {
        let dir = TempDir::new().expect("tempdir");
        write_stored(
            &dir,
            &stored(
                UpdateOutcome::Available("9.9.9".to_string()),
                "Run `zeal update`",
            ),
        );
        let checker = Arc::new(Counting {
            calls: mpsc::unbounded_channel().0,
            outcome: UpdateOutcome::Unavailable(UpdateState::Offline, "offline".to_string()),
        });
        let updates = Updates::new(checker, dir.path());
        assert!(matches!(
            updates.check_on_request().await,
            Some(ServerEvent::UpdateStatus { latest_version: None, message, .. })
                if message == "offline"
        ));
        assert!(updates.newer().is_some());
    }

    #[tokio::test]
    async fn check_for_update_answers_the_asking_client() {
        let dir = TempDir::new().expect("tempdir");
        let (engine, mut calls) = engine(
            &dir,
            UpdateChannel::Off,
            UpdateOutcome::Available("9.9.9".to_string()),
        );
        let mut client = InProcessClient::connect(engine).await.expect("connect");
        client
            .send_command(ClientCommand::CheckForUpdate)
            .await
            .expect("send");
        let envelope = timeout(Duration::from_secs(30), client.recv_event())
            .await
            .expect("in time")
            .expect("recv")
            .expect("open");
        assert_eq!(
            envelope.event,
            ServerEvent::UpdateStatus {
                current_version: CURRENT_VERSION.to_string(),
                latest_version: Some("9.9.9".to_string()),
                message: "Zeal 9.9.9 is available. Run `zeal update`.".to_string(),
                state: UpdateState::Available,
            }
        );
        assert!(calls.try_recv().is_ok());
    }

    /// Asks for the settings and then for something whose answer ends the replies.
    async fn replies_to_get_settings(engine: Arc<CoreEngine>) -> Vec<ServerEvent> {
        let mut client = InProcessClient::connect(engine).await.expect("connect");
        for command in [ClientCommand::GetSettings, ClientCommand::ListSessions] {
            client.send_command(command).await.expect("send");
        }
        let mut replies = Vec::new();
        loop {
            let envelope = timeout(Duration::from_secs(30), client.recv_event())
                .await
                .expect("in time")
                .expect("recv")
                .expect("open");
            if matches!(envelope.event, ServerEvent::SessionList { .. }) {
                return replies;
            }
            replies.push(envelope.event);
        }
    }

    fn write_stored(dir: &TempDir, result: &Stored) {
        std::fs::write(
            dir.path().join(STATE_FILE),
            serde_json::to_vec(result).expect("json"),
        )
        .expect("write");
    }

    #[tokio::test]
    async fn get_settings_also_answers_with_a_stored_newer_version() {
        let dir = TempDir::new().expect("tempdir");
        write_stored(
            &dir,
            &stored(
                UpdateOutcome::Available("9.9.9".to_string()),
                "Run `zeal update`",
            ),
        );
        let (engine, mut calls) = engine(&dir, UpdateChannel::Stable, UpdateOutcome::UpToDate);
        let mut others = engine.subscribe_broadcast();

        let replies = replies_to_get_settings(engine).await;

        assert!(
            matches!(
                replies.as_slice(),
                [
                    ServerEvent::SettingsSnapshot { .. },
                    ServerEvent::UpdateStatus { latest_version: Some(version), .. },
                ] if version == "9.9.9"
            ),
            "{replies:?}"
        );
        assert!(others.try_recv().is_err(), "only the asking client is told");
        assert!(calls.try_recv().is_err(), "no request");
    }

    #[tokio::test]
    async fn get_settings_tells_nothing_about_other_stored_results() {
        let newer = || {
            stored(
                UpdateOutcome::Available("9.9.9".to_string()),
                "Run `zeal update`",
            )
        };
        let mut old = newer();
        old.checked_at -= INTERVAL.as_secs();
        let mut other_program = newer();
        other_program.current_version = "0.0.0".to_string();
        for result in [
            old,
            other_program,
            stored(UpdateOutcome::UpToDate, "Run `zeal update`"),
        ] {
            let dir = TempDir::new().expect("tempdir");
            write_stored(&dir, &result);
            let (engine, mut calls) = engine(&dir, UpdateChannel::Stable, UpdateOutcome::UpToDate);
            let replies = replies_to_get_settings(engine).await;
            assert!(
                matches!(replies.as_slice(), [ServerEvent::SettingsSnapshot { .. }]),
                "{result:?}: {replies:?}"
            );
            assert!(calls.try_recv().is_err(), "no request");
        }
    }

    #[test]
    fn text_from_outside_is_short_and_has_no_control_characters() {
        let outcome = UpdateOutcome::Unavailable(
            UpdateState::Failed,
            format!("bad\u{1b}]0;x\u{7}\n\u{202e}{}", "a".repeat(1000)),
        );
        let result = stored(outcome, "Run `zeal update`");
        assert!(
            result.message.starts_with("bad]0;xaaa"),
            "{}",
            result.message
        );
        assert_eq!(result.message.chars().count(), MAX_TEXT_CHARS);
    }

    #[tokio::test]
    async fn a_build_without_a_key_checks_nothing() {
        let source = zeal_update::http_source("http://127.0.0.1:9/".parse().expect("url"));
        let outcome = ReleaseCheck::new(source, None).check().await;
        assert_eq!(
            outcome,
            UpdateOutcome::Unavailable(UpdateState::Unsupported, UpdateError::NoKey.to_string())
        );
    }

    /// A release server that always fails in one way.
    struct Failing(fn() -> UpdateError);

    impl ReleaseSource for Failing {
        fn manifest<'a>(
            &'a self,
        ) -> zeal_update::BoxFuture<'a, Result<(Vec<u8>, String), UpdateError>> {
            Box::pin(async move { Err(self.0()) })
        }

        fn artifact<'a>(
            &'a self,
            _version: &'a Version,
            _file: &'a str,
        ) -> zeal_update::BoxFuture<'a, Result<zeal_update::ByteStream, UpdateError>> {
            Box::pin(async move { Err(self.0()) })
        }
    }

    #[tokio::test]
    async fn each_failed_check_has_its_own_state() {
        let cases: [(fn() -> UpdateError, UpdateState); 4] = [
            (
                || UpdateError::Network("refused".into()),
                UpdateState::Offline,
            ),
            (|| UpdateError::NoRelease, UpdateState::NoRelease),
            (|| UpdateError::NoPackage, UpdateState::Unsupported),
            (|| UpdateError::BadSignature, UpdateState::Failed),
        ];
        let key = "A".repeat(43) + "=";
        for (error, state) in cases {
            let key = ReleaseKey::from_base64(&key).expect("key");
            let outcome = ReleaseCheck::new(Failing(error), Some(key)).check().await;
            assert_eq!(
                outcome,
                UpdateOutcome::Unavailable(state, error().to_string())
            );
        }
    }

    #[test]
    fn a_managed_install_is_told_how_to_upgrade() {
        let step = "Run `winget upgrade P541M.Zeal`";
        let check = ReleaseCheck::github().managed_by(Some(step));
        assert_eq!(check.upgrade_step(), step);
        let result = stored(UpdateOutcome::Available("9.9.9".to_string()), step);
        assert_eq!(
            result.message,
            "Zeal 9.9.9 is available. Run `winget upgrade P541M.Zeal`."
        );
    }
}
