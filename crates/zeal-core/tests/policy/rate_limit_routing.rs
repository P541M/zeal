use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendTurnRequest, ChildPidCallback,
    PermissionCallback,
};
use zeal_core::{
    BackendRegistry, CommandOutcome, CoreEngine, EventStore, RateLimitTracker, RoutingConfig,
    ZealConfig,
};
use zeal_protocol::{
    AutonomyMode, BackendKind, ClientCommand, EventEnvelope, ProviderHealthStatus, ServerEvent,
};

struct RateLimitMockBackend {
    kind: BackendKind,
    reset_at_unix: Option<i64>,
    message: String,
}

impl AgentBackend for RateLimitMockBackend {
    fn kind(&self) -> BackendKind {
        self.kind
    }

    fn run_turn<'a>(
        &'a self,
        _req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        _on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        let reset = self.reset_at_unix;
        let msg = self.message.clone();
        Box::pin(async move {
            let _ = event_tx
                .send(BackendEvent::RateLimitHit {
                    reset_at_unix: reset,
                    message: msg,
                })
                .await;
            let _ = event_tx.send(BackendEvent::TurnCompleted).await;
            Ok(())
        })
    }
}

#[test]
fn rate_limit_marks_backend_cooling_down_and_auto_expires() {
    let tracker = RateLimitTracker::new(RoutingConfig::default());
    assert_eq!(
        tracker.status(BackendKind::Claude, 900),
        ProviderHealthStatus::Ready
    );

    tracker.record_rate_limit(BackendKind::Claude, Some(1000), 900);
    assert_eq!(
        tracker.status(BackendKind::Claude, 950),
        ProviderHealthStatus::RateLimited {
            reset_at_unix: Some(1000),
        }
    );
    assert_eq!(
        tracker.status(BackendKind::Claude, 1001),
        ProviderHealthStatus::Ready
    );

    // Without an explicit reset timestamp, default cooldown applies.
    tracker.record_rate_limit(BackendKind::Codex, None, 2000);
    assert_eq!(
        tracker.status(BackendKind::Codex, 2299),
        ProviderHealthStatus::RateLimited {
            reset_at_unix: Some(2300),
        }
    );
    assert_eq!(
        tracker.status(BackendKind::Codex, 2300),
        ProviderHealthStatus::Ready
    );
}

#[test]
fn resolve_available_skips_rate_limited_and_errors_cleanly_when_all_limited() {
    let config = RoutingConfig {
        default_backend: None,
        fallback_order: vec![BackendKind::Claude, BackendKind::Codex, BackendKind::Native],
        default_cooldown_secs: 300,
    };
    let tracker = RateLimitTracker::new(config);
    let available = [BackendKind::Claude, BackendKind::Codex, BackendKind::Native];

    // Preferred Claude ready -> Claude.
    assert_eq!(
        tracker.resolve_available(Some(BackendKind::Claude), &available, 100),
        Ok(BackendKind::Claude)
    );

    // Rate limit Claude -> skips to Codex.
    tracker.record_rate_limit(BackendKind::Claude, Some(500), 100);
    assert_eq!(
        tracker.resolve_available(Some(BackendKind::Claude), &available, 200),
        Ok(BackendKind::Codex)
    );

    // Rate limit Codex and Native too -> returns Err(Some(earliest_reset)) without looping.
    tracker.record_rate_limit(BackendKind::Codex, Some(400), 100);
    tracker.record_rate_limit(BackendKind::Native, Some(600), 100);
    assert_eq!(
        tracker.resolve_available(Some(BackendKind::Claude), &available, 200),
        Err(Some(400))
    );

    // Empty available list -> returns Err(None).
    assert_eq!(tracker.resolve_available(None, &[], 200), Err(None));
}

#[tokio::test]
async fn core_engine_broadcasts_provider_health_updated_on_rate_limit_hit() {
    let dir = TempDir::new().expect("tempdir");
    let ws = dir.path().join("ws");
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&ws).expect("create ws");
    std::fs::create_dir_all(&state_dir).expect("create state");

    let store = Arc::new(EventStore::open(&state_dir.join("zeal.db")).expect("open store"));
    let future_reset = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("time")
        .as_secs() as i64
        + 600;

    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(RateLimitMockBackend {
        kind: BackendKind::Claude,
        reset_at_unix: Some(future_reset),
        message: "429 quota exceeded".to_string(),
    }));

    let engine = CoreEngine::with_shared_store(
        store,
        ZealConfig::default(),
        state_dir,
        reg,
        BackendKind::Claude,
    );
    let mut rx = engine.subscribe_broadcast();

    let sid = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.to_string_lossy().into_owned(),
                title: Some("Rate Limit Test".to_string()),
                backend: Some(BackendKind::Claude),
                model: None,
                autonomy_mode: Some(AutonomyMode::Supervised),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create")
    {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("unexpected: {other:?}"),
    };

    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: sid.clone(),
                content: "trigger rate limit".to_string(),
            },
            true,
        )
        .await
        .expect("send");

    let mut saw_health_update = false;
    let deadline = tokio::time::sleep(Duration::from_secs(10));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            () = &mut deadline => panic!("timed out waiting for idle"),
            res = rx.recv() => {
                if let Ok(EventEnvelope { session_id, event, .. }) = res
                    // The health list is live only, so it names no session.
                    && (session_id == sid || session_id.is_empty())
                {
                    if let ServerEvent::ProviderHealthUpdated { ref providers } = event
                        && providers.iter().any(|p| {
                            p.backend == BackendKind::Claude
                                && matches!(
                                    p.status,
                                    ProviderHealthStatus::RateLimited {
                                        reset_at_unix: Some(ts)
                                    } if ts == future_reset
                                )
                        })
                    {
                        saw_health_update = true;
                    } else if matches!(event, ServerEvent::AgentStateChanged { ref state } if state == "idle") {
                        break;
                    }
                }
            }
        }
    }

    assert!(
        saw_health_update,
        "expected ProviderHealthUpdated broadcast after RateLimitHit"
    );

    // CheckProviderHealth returns Direct snapshot reflecting Claude cooldown.
    let check = engine
        .handle_command(ClientCommand::CheckProviderHealth, false)
        .await
        .expect("check provider health");
    match check {
        CommandOutcome::Direct(ServerEvent::ProviderHealthUpdated { providers }) => {
            assert!(providers.iter().any(|p| {
                p.backend == BackendKind::Claude
                    && matches!(p.status, ProviderHealthStatus::RateLimited { .. })
            }));
        }
        other => panic!("unexpected CheckProviderHealth outcome: {other:?}"),
    }

    // Engine accessor exposes the same tracker for Phase 3C.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("time")
        .as_secs() as i64;
    assert_eq!(
        engine.rate_limits().status(BackendKind::Claude, now),
        ProviderHealthStatus::RateLimited {
            reset_at_unix: Some(future_reset),
        }
    );
}

#[tokio::test]
async fn create_session_honors_routing_default_backend_and_explicit_override() {
    let dir = TempDir::new().expect("tempdir");
    let ws = dir.path().join("ws");
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&ws).expect("create ws");
    std::fs::create_dir_all(&state_dir).expect("create state");

    let store = Arc::new(EventStore::open(&state_dir.join("zeal.db")).expect("open store"));
    let mut cfg = ZealConfig::default();
    cfg.routing.default_backend = Some(BackendKind::Codex);
    let engine = CoreEngine::with_shared_store(
        Arc::clone(&store),
        cfg,
        state_dir,
        BackendRegistry::echo_only(),
        BackendKind::Claude,
    );

    let ws_str = ws.to_string_lossy().into_owned();
    let default_sid = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws_str.clone(),
                title: Some("Default".to_string()),
                backend: None,
                model: None,
                autonomy_mode: None,
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create default")
    {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(
        store.get_session(&default_sid).expect("get").active_backend,
        BackendKind::Codex
    );

    let explicit_sid = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws_str,
                title: Some("Explicit".to_string()),
                backend: Some(BackendKind::Native),
                model: None,
                autonomy_mode: None,
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create explicit")
    {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(
        store
            .get_session(&explicit_sid)
            .expect("get")
            .active_backend,
        BackendKind::Native
    );
}

#[test]
fn turning_a_provider_off_never_moves_work_to_the_paid_api() {
    use BackendKind::{Claude, Codex, Native};
    let tracker = |fallback_order: Vec<BackendKind>, default_backend| {
        RateLimitTracker::new(RoutingConfig {
            default_backend,
            fallback_order,
            default_cooldown_secs: 300,
        })
    };
    let resolve = |tracker: &RateLimitTracker, off: &[BackendKind], available: &[BackendKind]| {
        tracker.resolve_enabled(Some(Claude), available, |b| !off.contains(&b), 100)
    };
    let all = [Claude, Codex, Native];

    let routing = tracker(all.to_vec(), None);
    assert_eq!(resolve(&routing, &[Claude], &all), Ok(Codex));
    assert_eq!(resolve(&routing, &[Claude, Codex], &all), Err(None));
    // Native is still taken when a cooldown would have led there with everything on.
    let cooling = tracker(all.to_vec(), None);
    cooling.record_rate_limit(Claude, Some(500), 100);
    assert_eq!(resolve(&cooling, &[Codex], &[Claude, Native]), Ok(Native));
    routing.record_rate_limit(Codex, Some(500), 100);
    assert_eq!(resolve(&routing, &[Claude], &all), Err(Some(500)));

    // A default of Native does not count when the caller prefers Claude, as the queue does.
    let native_default = tracker(all.to_vec(), Some(Native));
    assert_eq!(resolve(&native_default, &[Claude, Codex], &all), Err(None));

    let native_second = tracker(vec![Claude, Native, Codex], None);
    assert_eq!(resolve(&native_second, &[Claude], &all), Ok(Codex));
}
