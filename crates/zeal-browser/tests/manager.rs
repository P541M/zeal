mod support;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use support::fake_cdp::{FakeBrowser, FakeLauncher, attached, probe_gate};
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout};
use zeal_browser::BrowserError;
use zeal_browser::manager::{BrowserManager, BrowserOptions, PageAction, PageEvent};
use zeal_browser::url_policy::{Origin, PageUrl, parse_page_url};
use zeal_protocol::{BrowserInput, BrowserKey, BrowserMouseKind, BrowserPhase, SecretText};

/// Only guards against hanging.
const WAIT: Duration = Duration::from_secs(60);

const LOCAL: &str = "http://localhost:3000/";
const PUBLIC: &str = "http://a.test/";

struct Fixture {
    dir: TempDir,
    launcher: Arc<FakeLauncher>,
    manager: Arc<BrowserManager>,
    events: mpsc::Receiver<PageEvent>,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        for name in ["ws", "other-ws"] {
            std::fs::create_dir_all(dir.path().join(name)).expect("workspace");
        }
        let launcher = Arc::new(FakeLauncher::default());
        let (tx, events) = mpsc::channel(4096);
        let manager = BrowserManager::new(dir.path().join("state"), launcher.clone(), tx);
        manager.set_options(BrowserOptions {
            executable: Some(dir.path().join("fake-browser")),
            ..BrowserOptions::default()
        });
        Self {
            dir,
            launcher,
            manager,
            events,
        }
    }

    fn ws(&self) -> PathBuf {
        self.dir.path().join("ws")
    }

    async fn open_in(
        &self,
        session: &str,
        workspace: &Path,
        url: &str,
    ) -> Result<(), BrowserError> {
        let target = page(url);
        timeout(WAIT, self.manager.open(session, workspace, &target, false))
            .await
            .expect("open timeout")
            .map(|_| ())
    }

    async fn open(&self, session: &str, url: &str) {
        let ws = self.ws();
        self.open_in(session, &ws, url).await.expect("open");
    }

    async fn act(&self, url: &str, action: PageAction) -> Result<String, BrowserError> {
        timeout(WAIT, self.manager.act("s1", &origin(url), action))
            .await
            .expect("act timeout")
            .map(|result| result.text)
    }

    async fn event(&mut self, wanted: impl Fn(&PageEvent) -> bool) -> PageEvent {
        self.event_within(WAIT, wanted).await
    }

    async fn event_within(
        &mut self,
        limit: Duration,
        wanted: impl Fn(&PageEvent) -> bool,
    ) -> PageEvent {
        timeout(limit, async {
            loop {
                let event = self.events.recv().await.expect("events");
                if wanted(&event) {
                    return event;
                }
            }
        })
        .await
        .expect("event timeout")
    }

    fn browser(&self) -> Arc<FakeBrowser> {
        self.launcher.browser(0)
    }
}

fn page(url: &str) -> PageUrl {
    parse_page_url(url).expect("page url")
}

fn origin(url: &str) -> Origin {
    page(url).origin
}

/// A local server for the proxy to reach, so that a test can see the gate.
async fn local_server(fixture: &Fixture) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    *fixture.launcher.probe_port.lock().expect("probe") =
        Some(listener.local_addr().expect("address").port());
    tokio::spawn(async move { while listener.accept().await.is_ok() {} });
}

fn gate_at(browser: &FakeBrowser, method: &str) -> Vec<bool> {
    browser
        .calls()
        .iter()
        .filter(|call| call.method == method)
        .filter_map(|call| call.gate_open)
        .collect()
}

fn is_closed_status(event: &PageEvent) -> bool {
    matches!(
        event,
        PageEvent::Status {
            phase: BrowserPhase::Closed,
            ..
        }
    )
}

#[tokio::test]
async fn opening_starts_one_browser_per_workspace() {
    let f = Fixture::new();
    f.open("s1", LOCAL).await;
    f.open("s2", LOCAL).await;
    assert_eq!(f.launcher.launches(), 1);
    assert_eq!(f.browser().count("Target.createTarget"), 2);

    let other = f.dir.path().join("other-ws");
    f.open_in("s3", &other, LOCAL).await.expect("open");
    assert_eq!(f.launcher.launches(), 2);
    let (first, second) = (f.browser(), f.launcher.browser(1));
    assert_ne!(first.spec.profile_dir, second.spec.profile_dir);
    assert!(
        first
            .spec
            .profile_dir
            .starts_with(f.dir.path().join("state").join("browser"))
    );
    assert!(first.spec.profile_dir.ends_with("profile"));
}

#[tokio::test]
async fn pages_are_set_up_before_the_first_navigation() {
    let f = Fixture::new();
    f.open("s1", LOCAL).await;
    let methods = f.browser().methods();
    let position = |wanted: &str| {
        methods
            .iter()
            .position(|method| method == wanted)
            .unwrap_or_else(|| panic!("{wanted} in {methods:?}"))
    };
    let order = [
        "Browser.getVersion",
        "Target.createTarget",
        "Fetch.enable",
        "Page.enable",
        "Runtime.enable",
        "Network.enable",
        "Log.enable",
        "Emulation.setDeviceMetricsOverride",
        "Page.setInterceptFileChooserDialog",
        "Page.navigate",
    ];
    for pair in order.windows(2) {
        assert!(
            position(pair[0]) < position(pair[1]),
            "{pair:?}: {methods:?}"
        );
    }
}

const METRICS: &str = "Emulation.setDeviceMetricsOverride";

fn zoomed(f: &Fixture, zoom_percent: u16) -> BrowserOptions {
    BrowserOptions {
        executable: Some(f.dir.path().join("fake-browser")),
        zoom_percent,
        ..BrowserOptions::default()
    }
}

#[tokio::test]
async fn zoom_applies_to_new_and_open_pages() {
    let f = Fixture::new();
    f.manager.set_options(zoomed(&f, 200));
    f.open("s1", PUBLIC).await;
    let browser = f.browser();
    let metrics = |browser: &FakeBrowser| {
        browser
            .calls()
            .into_iter()
            .filter(|call| call.method == METRICS)
            .map(|call| call.params)
            .collect::<Vec<_>>()
    };
    let first = &metrics(&browser)[0];
    assert_eq!(first["width"], 640);
    assert_eq!(first["height"], 400);
    assert_eq!(first["deviceScaleFactor"], 2.0);

    // A scroll without an element goes to the middle of the zoomed page.
    let scroll = PageAction::Scroll {
        dy: 100,
        r#ref: None,
    };
    f.act(PUBLIC, scroll).await.expect("scroll");
    let wheel = browser
        .calls()
        .into_iter()
        .rfind(|call| call.params["type"] == "mouseWheel")
        .expect("wheel");
    assert_eq!(
        (&wheel.params["x"], &wheel.params["y"]),
        (&json!(320), &json!(200))
    );

    f.manager.set_options(zoomed(&f, 100));
    browser.wait_count(METRICS, 2).await;
    assert_eq!(metrics(&browser)[1]["width"], 1280);

    // A change waits for the click of the agent that is running.
    f.act(PUBLIC, PageAction::Snapshot).await.expect("snapshot");
    browser.hold("DOM.getBoxModel");
    let manager = f.manager.clone();
    let click = tokio::spawn(async move {
        manager
            .act("s1", &origin(PUBLIC), PageAction::Click { r#ref: 7 })
            .await
    });
    browser.wait_count("DOM.getBoxModel", 1).await;
    // The same value again changes nothing.
    f.manager.set_options(zoomed(&f, 100));
    f.manager.set_options(zoomed(&f, 150));
    browser.release("DOM.getBoxModel");
    timeout(WAIT, click)
        .await
        .expect("click timeout")
        .expect("join")
        .expect("click");
    browser.wait_count(METRICS, 3).await;
    assert_eq!(browser.count(METRICS), 3);
    let calls = browser.calls();
    let released = calls
        .iter()
        .position(|call| call.params["type"] == "mouseReleased")
        .expect("released");
    let zoom = calls
        .iter()
        .rposition(|call| call.method == METRICS)
        .expect("metrics");
    assert!(released < zoom, "{released} < {zoom}");
}

#[tokio::test]
async fn the_page_fits_the_pane() {
    let mut f = Fixture::new();
    // Resize before opening: the first metrics call has the pane size.
    f.manager.resize("s1", 500, 900, 150);
    f.open("s1", PUBLIC).await;
    let browser = f.browser();
    let metrics = |browser: &FakeBrowser| {
        browser
            .calls()
            .into_iter()
            .filter(|call| call.method == METRICS)
            .map(|call| call.params)
            .collect::<Vec<_>>()
    };
    let first = &metrics(&browser)[0];
    assert_eq!(first["width"], 500);
    assert_eq!(first["height"], 900);
    assert_eq!(first["deviceScaleFactor"], 1.5);

    // Resize while watched: new metrics, then stop, then start with new limits, and no status.
    f.manager.watch("s1", true).await;
    browser.wait_count("Page.startScreencast", 1).await;
    while f.events.try_recv().is_ok() {}
    f.manager.resize("s1", 800, 600, 100);
    browser.wait_count("Page.startScreencast", 2).await;
    let second = &metrics(&browser)[1];
    assert_eq!(second["width"], 800);
    assert_eq!(second["height"], 600);
    assert_eq!(second["deviceScaleFactor"], 1.0);
    let calls = browser.calls();
    let resized_at = calls
        .iter()
        .rposition(|call| call.method == METRICS)
        .expect("metrics");
    let stopped_at = calls
        .iter()
        .rposition(|call| call.method == "Page.stopScreencast")
        .expect("stop");
    let started_at = calls
        .iter()
        .rposition(|call| call.method == "Page.startScreencast")
        .expect("start");
    assert!(resized_at < stopped_at && stopped_at < started_at);
    assert_eq!(calls[started_at].params["maxWidth"], 800);
    assert_eq!(calls[started_at].params["maxHeight"], 600);
    while let Ok(event) = f.events.try_recv() {
        assert!(
            !matches!(event, PageEvent::Status { .. }),
            "resize must not emit status: {event:?}"
        );
    }

    // The same size again sends nothing.
    f.manager.resize("s1", 800, 600, 100);
    tokio::task::yield_now().await;
    assert_eq!(browser.count(METRICS), 2);
    assert_eq!(browser.count("Page.startScreencast"), 2);

    // Two quick resizes behind a held click give one metrics call with the last size, after release.
    f.act(PUBLIC, PageAction::Snapshot).await.expect("snapshot");
    browser.hold("DOM.getBoxModel");
    let manager = f.manager.clone();
    let click = tokio::spawn(async move {
        manager
            .act("s1", &origin(PUBLIC), PageAction::Click { r#ref: 7 })
            .await
    });
    browser.wait_count("DOM.getBoxModel", 1).await;
    f.manager.resize("s1", 700, 500, 100);
    f.manager.resize("s1", 640, 480, 125);
    browser.release("DOM.getBoxModel");
    timeout(WAIT, click)
        .await
        .expect("click timeout")
        .expect("join")
        .expect("click");
    browser.wait_count(METRICS, 3).await;
    browser.wait_count("Page.startScreencast", 3).await;
    assert_eq!(browser.count(METRICS), 3);
    let last = &metrics(&browser)[2];
    assert_eq!(last["width"], 640);
    assert_eq!(last["height"], 480);
    assert_eq!(last["deviceScaleFactor"], 1.25);
    let calls = browser.calls();
    let released = calls
        .iter()
        .position(|call| call.params["type"] == "mouseReleased")
        .expect("released");
    let resized = calls
        .iter()
        .rposition(|call| call.method == METRICS)
        .expect("metrics");
    assert!(released < resized, "{released} < {resized}");
}

#[tokio::test]
async fn input_for_an_old_picture_is_dropped() {
    let f = Fixture::new();
    f.open("s1", PUBLIC).await;
    let browser = f.browser();
    f.manager.set_takeover("s1", true).await.expect("take");
    f.manager.resize("s1", 600, 400, 100);
    browser.wait_count(METRICS, 2).await;

    let mouse_events = || {
        browser
            .calls()
            .into_iter()
            .filter(|call| call.method == "Input.dispatchMouseEvent")
            .collect::<Vec<_>>()
    };

    // Stale Down, Move and Wheel are dropped.
    for stale in [
        BrowserInput::Mouse {
            kind: BrowserMouseKind::Down,
            x: 10,
            y: 10,
            click_count: 1,
            page: (1280, 800),
        },
        BrowserInput::Mouse {
            kind: BrowserMouseKind::Move,
            x: 20,
            y: 20,
            click_count: 0,
            page: (1280, 800),
        },
        BrowserInput::Wheel {
            x: 10,
            y: 10,
            dy: 50,
            page: (1280, 800),
        },
    ] {
        f.manager.user_input("s1", stale).await.expect("input");
    }
    assert!(mouse_events().is_empty());

    // Stale Up is always sent so a button cannot stay pressed.
    f.manager
        .user_input(
            "s1",
            BrowserInput::Mouse {
                kind: BrowserMouseKind::Up,
                x: 10,
                y: 10,
                click_count: 1,
                page: (1280, 800),
            },
        )
        .await
        .expect("up");
    assert_eq!(mouse_events().len(), 1);
    assert_eq!(mouse_events()[0].params["type"], "mouseReleased");

    // Current size and off-by-1 size are sent.
    for page in [(600, 400), (599, 401)] {
        f.manager
            .user_input(
                "s1",
                BrowserInput::Mouse {
                    kind: BrowserMouseKind::Down,
                    x: 15,
                    y: 25,
                    click_count: 1,
                    page,
                },
            )
            .await
            .expect("down");
    }
    assert_eq!(mouse_events().len(), 3);
}

async fn open_first(f: &Fixture, url: &str) -> bool {
    let (ws, target) = (f.ws(), page(url));
    let ticket = f.manager.ticket("s1");
    timeout(WAIT, f.manager.open_first("s1", &ws, &target, ticket))
        .await
        .expect("open timeout")
        .expect("open")
}

#[tokio::test]
async fn a_start_page_opens_only_without_a_page() {
    let f = Fixture::new();
    assert!(open_first(&f, PUBLIC).await);
    assert!(!open_first(&f, "http://b.test/").await);
    assert_eq!(f.browser().count("Page.navigate"), 1);
    // The user asked for it, so the agent has no approval.
    assert!(!f.manager.is_approved("s1", &origin(PUBLIC)));

    // A page that the agent is opening at the same time keeps its address.
    let f = Arc::new(Fixture::new());
    f.open("s2", LOCAL).await;
    let browser = f.browser();
    browser.hold("Target.createTarget");
    let agent = {
        let f = Arc::clone(&f);
        tokio::spawn(async move { f.open("s1", LOCAL).await })
    };
    browser.wait_count("Target.createTarget", 2).await;
    let start = {
        let f = Arc::clone(&f);
        tokio::spawn(async move { open_first(&f, PUBLIC).await })
    };
    tokio::task::yield_now().await;
    browser.release("Target.createTarget");
    agent.await.expect("agent");
    assert!(!start.await.expect("start page"));
    assert!(
        browser
            .calls()
            .iter()
            .all(|call| call.params["url"] != PUBLIC)
    );
}

#[tokio::test]
async fn the_gate_closes_before_a_public_page_loads() {
    let f = Fixture::new();
    local_server(&f).await;
    f.open("s1", LOCAL).await;
    assert_eq!(gate_at(&f.browser(), "Fetch.continueRequest"), [true]);

    f.open("s1", PUBLIC).await;
    assert_eq!(
        gate_at(&f.browser(), "Fetch.continueRequest"),
        [true, false]
    );
    assert_eq!(gate_at(&f.browser(), "Page.navigate"), [true, false]);
}

#[tokio::test]
async fn from_public_to_local_goes_through_a_blank_page() {
    let f = Fixture::new();
    local_server(&f).await;
    f.open("s1", PUBLIC).await;
    f.open("s1", LOCAL).await;
    let browser = f.browser();
    let steps: Vec<(String, Option<bool>)> = browser
        .calls()
        .into_iter()
        .filter(|call| {
            matches!(
                call.method.as_str(),
                "Page.navigate" | "Page.resetNavigationHistory" | "ServiceWorker.stopAllWorkers"
            )
        })
        .map(|call| {
            let url = call.params["url"].as_str().unwrap_or(&call.method);
            (url.to_string(), call.gate_open)
        })
        .collect();
    let names: Vec<&str> = steps.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            PUBLIC,
            "Page.resetNavigationHistory",
            "about:blank",
            "Page.resetNavigationHistory",
            "ServiceWorker.stopAllWorkers",
            LOCAL,
        ]
    );
    assert_eq!(
        steps[2].1,
        Some(false),
        "closed while the public page is left"
    );
    assert_eq!(steps[5].1, Some(true), "open for the local page");
}

#[tokio::test]
async fn a_public_page_of_another_session_keeps_local_pages_closed() {
    let f = Fixture::new();
    f.open("s1", PUBLIC).await;
    let ws = f.ws();
    let err = f.open_in("s2", &ws, LOCAL).await.expect_err("refused");
    assert!(matches!(err, BrowserError::Refused(_)), "{err}");
    assert!(err.to_string().contains("a.test"), "{err}");
}

#[tokio::test]
async fn a_redirect_to_an_unapproved_origin_is_blocked() {
    let f = Fixture::new();
    f.open("s1", LOCAL).await;
    f.browser()
        .redirect("http://a.test/", &["http://b.test/x?token=hunter2"]);
    let ws = f.ws();
    let err = f.open_in("s1", &ws, PUBLIC).await.expect_err("blocked");
    let text = err.to_string();
    assert!(text.contains("browser_open"), "{text}");
    assert!(text.contains("b.test"), "{text}");
    assert!(!text.contains("hunter2"), "{text}");
    let browser = f.browser();
    browser.wait_count("Fetch.failRequest", 1).await;
    let failed = browser
        .calls()
        .into_iter()
        .find(|call| call.method == "Fetch.failRequest")
        .expect("failRequest");
    assert_eq!(failed.params["errorReason"], "BlockedByClient");
}

#[tokio::test]
async fn a_public_page_cannot_redirect_to_a_local_address() {
    let f = Fixture::new();
    f.open("s1", LOCAL).await;
    f.browser()
        .redirect("http://a.test/", &["http://localhost:3000/admin"]);
    let ws = f.ws();
    let err = f.open_in("s1", &ws, PUBLIC).await.expect_err("blocked");
    assert!(err.to_string().contains("local address"), "{err}");
}

#[tokio::test]
async fn refused_addresses_never_reach_the_browser() {
    let f = Fixture::new();
    f.manager.set_options(BrowserOptions {
        executable: Some(f.dir.path().join("fake-browser")),
        blocked: vec!["blocked.test".parse().expect("pattern")],
        internal_deny: vec![4100],
        ..BrowserOptions::default()
    });
    let ws = f.ws();
    for url in [
        "http://blocked.test/",
        "http://127.0.0.1:4100/",
        "http://169.254.169.254/",
        "http://10.0.0.1/",
    ] {
        let err = f.open_in("s1", &ws, url).await.expect_err(url);
        assert!(matches!(err, BrowserError::Refused(_)), "{url}: {err}");
    }
    assert_eq!(f.launcher.launches(), 0);
}

#[tokio::test]
async fn changed_lists_apply_to_a_running_browser() {
    let f = Fixture::new();
    local_server(&f).await;
    f.open("s1", LOCAL).await;
    let browser = f.browser();
    let port = f.launcher.probe_port.lock().expect("probe").expect("port");
    assert!(probe_gate(browser.spec.proxy_port, port).await);
    f.manager.set_options(BrowserOptions {
        executable: Some(f.dir.path().join("fake-browser")),
        blocked: vec![format!("localhost:{port}").parse().expect("pattern")],
        ..BrowserOptions::default()
    });
    assert!(!probe_gate(browser.spec.proxy_port, port).await);
}

#[tokio::test]
async fn actions_fail_when_the_page_moved() {
    let f = Fixture::new();
    f.open("s1", PUBLIC).await;
    f.act(PUBLIC, PageAction::Snapshot).await.expect("snapshot");
    let browser = f.browser();
    browser.commit(&browser.page_session(0), "http://b.test/");
    for action in [
        PageAction::Click { r#ref: 7 },
        PageAction::Type {
            r#ref: 7,
            text: "hunter2".into(),
            submit: true,
        },
        PageAction::Eval {
            expression: "1".into(),
        },
    ] {
        let err = f.act(PUBLIC, action).await.expect_err("moved");
        assert!(matches!(err, BrowserError::PageChanged), "{err}");
    }
    assert_eq!(input_events(&browser), 0);
    assert_eq!(browser.count("Runtime.evaluate"), 0);
}

#[tokio::test]
async fn a_request_that_never_becomes_a_page_does_not_stop_later_actions() {
    let mut f = Fixture::new();
    local_server(&f).await;
    f.open("s1", LOCAL).await;
    let browser = f.browser();
    let session = browser.page_session(0);
    let paused = |request: &str, network: &str, url: &str| {
        browser.event(
            Some(&session),
            "Fetch.requestPaused",
            json!({ "requestId": request, "networkId": network, "frameId": "main",
                    "resourceType": "Document", "request": { "url": url } }),
        );
    };
    let failed = |network: &str| {
        browser.event(
            Some(&session),
            "Network.loadingFailed",
            json!({ "requestId": network, "type": "Document", "canceled": true,
                    "errorText": "net::ERR_ABORTED" }),
        );
    };

    // A link to a download on another local port.
    paused("r1", "n1", "http://localhost:8000/export.csv");
    browser.wait_count("Fetch.continueRequest", 2).await;
    let err = f.act(LOCAL, PageAction::Snapshot).await.expect_err("open");
    assert!(matches!(err, BrowserError::PageChanged), "{err}");

    // The end of another request changes nothing.
    failed("n0");
    f.event(|event| matches!(event, PageEvent::Log { .. }))
        .await;
    let err = f.act(LOCAL, PageAction::Snapshot).await.expect_err("open");
    assert!(matches!(err, BrowserError::PageChanged), "{err}");
    failed("n1");
    f.event(|event| matches!(event, PageEvent::Log { .. }))
        .await;
    f.act(LOCAL, PageAction::Snapshot).await.expect("snapshot");

    // A failed public request does not keep the gate closed either.
    f.manager.set_options(BrowserOptions {
        executable: Some(f.dir.path().join("fake-browser")),
        approved: vec!["a.test".parse().expect("pattern")],
        ..BrowserOptions::default()
    });
    let probe = f.launcher.probe_port.lock().expect("probe").expect("port");
    paused("r2", "n2", "http://a.test/export.csv");
    browser.wait_count("Fetch.continueRequest", 3).await;
    assert!(!probe_gate(browser.spec.proxy_port, probe).await);
    failed("n2");
    f.event(|event| matches!(event, PageEvent::Log { .. }))
        .await;
    assert!(probe_gate(browser.spec.proxy_port, probe).await);
}

fn input_events(browser: &FakeBrowser) -> usize {
    browser
        .methods()
        .iter()
        .filter(|method| method.starts_with("Input."))
        .count()
}

#[tokio::test]
async fn an_action_that_waited_checks_again_before_it_sends_input() {
    for takeover in [true, false] {
        let f = Fixture::new();
        f.open("s1", PUBLIC).await;
        f.act(PUBLIC, PageAction::Snapshot).await.expect("snapshot");
        let browser = f.browser();
        browser.hold("DOM.getBoxModel");
        let manager = f.manager.clone();
        let click = tokio::spawn(async move {
            manager
                .act("s1", &origin(PUBLIC), PageAction::Click { r#ref: 7 })
                .await
        });
        browser.wait_count("DOM.getBoxModel", 1).await;
        if takeover {
            timeout(WAIT, f.manager.set_takeover("s1", true))
                .await
                .expect("takeover does not wait for the action")
                .expect("takeover");
        } else {
            browser.commit(&browser.page_session(0), "http://b.test/");
        }
        browser.release("DOM.getBoxModel");
        let err = timeout(WAIT, click)
            .await
            .expect("click timeout")
            .expect("join")
            .expect_err("nothing is clicked");
        match takeover {
            true => assert!(matches!(err, BrowserError::TakenOver), "{err}"),
            false => assert!(matches!(err, BrowserError::PageChanged), "{err}"),
        }
        assert_eq!(input_events(&browser), 0);
    }
}

#[tokio::test]
async fn the_last_click_of_the_agent_is_reported_until_the_page_changes() {
    let mut f = Fixture::new();
    f.open("s1", PUBLIC).await;
    let clicked = |event: &PageEvent| matches!(event, PageEvent::Status { click: Some(_), .. });
    let cleared = |event: &PageEvent| matches!(event, PageEvent::Status { click: None, .. });
    for change in ["scroll", "takeover", "navigation"] {
        while f.events.try_recv().is_ok() {}
        f.act(PUBLIC, PageAction::Snapshot).await.expect("snapshot");
        f.act(PUBLIC, PageAction::Click { r#ref: 7 })
            .await
            .expect("click");
        let PageEvent::Status { click, phase, .. } = f.event(clicked).await else {
            unreachable!("filtered above");
        };
        let press = f
            .browser()
            .calls()
            .into_iter()
            .rfind(|call| call.params["type"] == "mousePressed")
            .expect("press");
        let (x, y) = click.expect("click");
        assert_eq!(press.params["x"], x);
        assert_eq!(press.params["y"], y);
        assert_eq!(phase, BrowserPhase::Ready);
        match change {
            "scroll" => {
                let scroll = PageAction::Scroll {
                    dy: 100,
                    r#ref: None,
                };
                f.act(PUBLIC, scroll).await.expect("scroll");
            }
            "takeover" => {
                f.manager.set_takeover("s1", true).await.expect("take");
                f.event(cleared).await;
                f.manager.set_takeover("s1", false).await.expect("give");
            }
            _ => f
                .browser()
                .commit(&f.browser().page_session(0), "http://b.test/"),
        }
        f.event(cleared).await;
    }
}

#[tokio::test]
async fn takeover_stops_agent_actions_and_old_refs() {
    let f = Fixture::new();
    f.open("s1", PUBLIC).await;
    f.act(PUBLIC, PageAction::Snapshot).await.expect("snapshot");
    f.manager.set_takeover("s1", true).await.expect("take");

    let err = f
        .act(PUBLIC, PageAction::Click { r#ref: 7 })
        .await
        .expect_err("taken over");
    assert!(matches!(err, BrowserError::TakenOver), "{err}");
    let ws = f.ws();
    let err = f.open_in("s1", &ws, PUBLIC).await.expect_err("taken over");
    assert!(matches!(err, BrowserError::TakenOver), "{err}");

    f.manager
        .set_takeover("s1", false)
        .await
        .expect("give back");
    let err = f
        .act(PUBLIC, PageAction::Click { r#ref: 7 })
        .await
        .expect_err("old reference");
    assert!(matches!(err, BrowserError::PageChanged), "{err}");

    f.act(PUBLIC, PageAction::Snapshot).await.expect("snapshot");
    f.act(PUBLIC, PageAction::Click { r#ref: 7 })
        .await
        .expect("click");
    let presses: Vec<Value> = f
        .browser()
        .calls()
        .into_iter()
        .filter(|call| call.method == "Input.dispatchMouseEvent")
        .map(|call| call.params)
        .collect();
    assert_eq!(presses.len(), 3);
    assert_eq!(presses[1]["type"], "mousePressed");
    assert_eq!(
        (&presses[1]["x"], &presses[1]["y"]),
        (&json!(20), &json!(30))
    );
}

#[tokio::test]
async fn the_user_opens_any_address_and_it_is_not_approved_for_the_agent() {
    let f = Fixture::new();
    f.manager.set_takeover("s1", true).await.expect("take");
    let ws = f.ws();
    let target = page(PUBLIC);
    timeout(WAIT, f.manager.open("s1", &ws, &target, true))
        .await
        .expect("timeout")
        .expect("open");
    assert!(!f.manager.is_approved("s1", &target.origin));
    assert!(f.manager.is_approved("s1", &origin(LOCAL)));
    assert_eq!(
        f.manager.origin("s1").expect("origin").origin,
        target.origin
    );
}

#[tokio::test]
async fn user_input_needs_takeover() {
    let f = Fixture::new();
    f.open("s1", LOCAL).await;
    let text = || BrowserInput::Text {
        text: SecretText::new("hunter2"),
    };
    let err = timeout(WAIT, f.manager.user_input("s1", text()))
        .await
        .expect("timeout")
        .expect_err("no takeover");
    assert!(matches!(err, BrowserError::Refused(_)), "{err}");
    assert_eq!(input_events(&f.browser()), 0);
    // A reload is the one thing that needs no control.
    timeout(WAIT, f.manager.user_input("s1", BrowserInput::Reload))
        .await
        .expect("timeout")
        .expect("reloaded");
    assert_eq!(f.browser().count("Page.reload"), 1);

    f.manager.set_takeover("s1", true).await.expect("take");
    timeout(WAIT, f.manager.user_input("s1", text()))
        .await
        .expect("timeout")
        .expect("typed");
    assert_eq!(f.browser().count("Input.insertText"), 1);
}

#[tokio::test]
async fn deliberate_input_takes_control_and_hover_does_not() {
    let f = Fixture::new();
    let text = || BrowserInput::Text {
        text: SecretText::new("hi"),
    };
    let mouse = |kind, click_count| BrowserInput::Mouse {
        kind,
        x: 10,
        y: 20,
        click_count,
        page: (1280, 800),
    };
    // Without an open page, nothing claims control.
    assert!(!f.manager.claim_for_input("s1", &text()).await);
    assert!(!f.manager.has_user_control("s1"));

    f.open("s1", LOCAL).await;
    // Hover and button release never claim control.
    for passive in [
        mouse(BrowserMouseKind::Move, 0),
        mouse(BrowserMouseKind::Up, 1),
    ] {
        assert!(!f.manager.claim_for_input("s1", &passive).await);
        assert!(!f.manager.has_user_control("s1"));
    }

    // Reload is allowed without taking control.
    assert!(f.manager.claim_for_input("s1", &BrowserInput::Reload).await);
    assert!(!f.manager.has_user_control("s1"));

    // Deliberate inputs each claim control.
    let deliberate = [
        mouse(BrowserMouseKind::Down, 1),
        BrowserInput::Wheel {
            x: 10,
            y: 20,
            dy: 80,
            page: (1280, 800),
        },
        text(),
        BrowserInput::Key {
            key: BrowserKey::Enter,
            shift: false,
        },
        BrowserInput::Back,
    ];
    for input in deliberate {
        assert!(f.manager.claim_for_input("s1", &input).await);
        assert!(f.manager.has_user_control("s1"));
        f.manager
            .set_takeover("s1", false)
            .await
            .expect("give back");
        assert!(!f.manager.has_user_control("s1"));
    }
}

#[tokio::test]
async fn input_while_the_agent_leaves_a_public_page_stops_its_navigation() {
    let f = Fixture::new();
    local_server(&f).await;
    f.open("s1", PUBLIC).await;
    let browser = f.browser();
    browser.hold("Page.navigate");
    let leaves = browser.count("Page.navigate") + 1;
    let manager = f.manager.clone();
    let ws = f.ws();
    let open = tokio::spawn(async move { manager.open("s1", &ws, &page(LOCAL), false).await });
    browser.wait_count("Page.navigate", leaves).await;

    assert!(f.manager.claim_for_input("s1", &BrowserInput::Back).await);
    browser.release("Page.navigate");
    let result = timeout(WAIT, open).await.expect("timeout").expect("join");
    assert!(matches!(result, Err(BrowserError::TakenOver)), "{result:?}");
    assert_eq!(browser.count("Page.navigate"), leaves);
}

#[tokio::test]
async fn input_of_the_user_waits_for_a_started_click() {
    let f = Fixture::new();
    f.open("s1", PUBLIC).await;
    f.act(PUBLIC, PageAction::Snapshot).await.expect("snapshot");
    let browser = f.browser();
    browser.hold("Input.dispatchMouseEvent");
    let manager = f.manager.clone();
    let click = tokio::spawn(async move {
        manager
            .act("s1", &origin(PUBLIC), PageAction::Click { r#ref: 7 })
            .await
    });
    browser.wait_count("Input.dispatchMouseEvent", 1).await;

    let frame_trees = browser.count("Page.getFrameTree");
    browser.hold("Page.getFrameTree");
    browser.release("Input.dispatchMouseEvent");
    browser
        .wait_count("Page.getFrameTree", frame_trees + 1)
        .await;

    browser.hold("Input.dispatchMouseEvent");
    browser.release("Page.getFrameTree");
    browser.wait_count("Input.dispatchMouseEvent", 2).await;

    let text = BrowserInput::Text {
        text: SecretText::new("after"),
    };
    assert!(f.manager.claim_for_input("s1", &text).await);
    let user_fut = f.manager.user_input("s1", text);
    tokio::pin!(user_fut);
    assert!(
        timeout(Duration::ZERO, &mut user_fut).await.is_err(),
        "user input must wait for the in-flight click to finish"
    );

    browser.release("Input.dispatchMouseEvent");
    let click_result = timeout(WAIT, click)
        .await
        .expect("click timeout")
        .expect("join");
    assert!(click_result.is_ok(), "{click_result:?}");
    timeout(WAIT, user_fut)
        .await
        .expect("user input timeout")
        .expect("user input");

    let input_calls: Vec<String> = browser
        .calls()
        .into_iter()
        .filter(|call| call.method.starts_with("Input."))
        .map(|call| {
            if call.method == "Input.dispatchMouseEvent" {
                call.params["type"].as_str().unwrap_or_default().to_string()
            } else {
                call.method
                    .strip_prefix("Input.")
                    .unwrap_or(&call.method)
                    .to_string()
            }
        })
        .collect();
    assert_eq!(
        input_calls,
        vec!["mouseMoved", "mousePressed", "mouseReleased", "insertText"]
    );
}

#[tokio::test]
async fn a_drag_keeps_the_button_down() {
    let f = Fixture::new();
    f.open("s1", LOCAL).await;
    f.manager.set_takeover("s1", true).await.expect("take");
    let mouse = |kind, x, click_count| BrowserInput::Mouse {
        kind,
        x,
        y: 50,
        click_count,
        page: (1280, 800),
    };
    for input in [
        mouse(BrowserMouseKind::Down, 10, 1),
        mouse(BrowserMouseKind::Move, 40, 1),
        mouse(BrowserMouseKind::Up, 40, 1),
        mouse(BrowserMouseKind::Move, 60, 0),
    ] {
        timeout(WAIT, f.manager.user_input("s1", input))
            .await
            .expect("timeout")
            .expect("input");
    }
    let moves: Vec<(String, i64)> = f
        .browser()
        .calls()
        .into_iter()
        .filter(|call| {
            call.method == "Input.dispatchMouseEvent" && call.params["type"] == "mouseMoved"
        })
        .map(|call| {
            (
                call.params["button"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                call.params["clickCount"].as_i64().unwrap_or(-1),
            )
        })
        .collect();
    assert_eq!(
        moves,
        vec![("left".to_string(), 0), ("none".to_string(), 0)]
    );
}

#[tokio::test]
async fn the_user_can_go_back() {
    let f = Fixture::new();
    f.open("s1", PUBLIC).await;
    f.open("s1", "http://b.test/").await;
    f.manager.set_takeover("s1", true).await.expect("take");
    timeout(WAIT, f.manager.user_input("s1", BrowserInput::Back))
        .await
        .expect("timeout")
        .expect("back");
    assert_eq!(f.browser().count("Page.navigateToHistoryEntry"), 1);
}

#[tokio::test]
async fn a_public_document_without_a_request_closes_the_gate() {
    let f = Fixture::new();
    local_server(&f).await;
    f.open("s1", LOCAL).await;
    let browser = f.browser();
    let port = f.launcher.probe_port.lock().expect("probe").expect("port");
    assert!(probe_gate(browser.spec.proxy_port, port).await);
    browser.commit(&browser.page_session(0), PUBLIC);
    browser.wait_count("Page.resetNavigationHistory", 1).await;
    assert!(!probe_gate(browser.spec.proxy_port, port).await);
}

#[tokio::test]
async fn a_takeover_between_move_and_press_stops_the_click() {
    let f = Fixture::new();
    f.open("s1", PUBLIC).await;
    f.act(PUBLIC, PageAction::Snapshot).await.expect("snapshot");
    let browser = f.browser();
    browser.hold("Input.dispatchMouseEvent");
    let manager = f.manager.clone();
    let click = tokio::spawn(async move {
        manager
            .act("s1", &origin(PUBLIC), PageAction::Click { r#ref: 7 })
            .await
    });
    browser.wait_count("Input.dispatchMouseEvent", 1).await;
    f.manager.set_takeover("s1", true).await.expect("take");
    browser.release("Input.dispatchMouseEvent");
    let err = timeout(WAIT, click)
        .await
        .expect("click timeout")
        .expect("join")
        .expect_err("not pressed");
    assert!(matches!(err, BrowserError::TakenOver), "{err}");
    assert_eq!(browser.count("Input.dispatchMouseEvent"), 1);
}

#[tokio::test]
async fn a_crash_does_not_take_control_from_the_user() {
    let mut f = Fixture::new();
    f.open("s1", LOCAL).await;
    f.manager.set_takeover("s1", true).await.expect("take");
    f.browser().die();
    let closed = f.event(is_closed_status).await;
    assert!(matches!(
        closed,
        PageEvent::Status {
            taken_over: true,
            ..
        }
    ));
    let ws = f.ws();
    let err = f.open_in("s1", &ws, LOCAL).await.expect_err("taken over");
    assert!(matches!(err, BrowserError::TakenOver), "{err}");
}

#[tokio::test]
async fn a_failed_open_is_reported_as_failed() {
    let mut f = Fixture::new();
    f.open("s1", LOCAL).await;
    f.browser().redirect("http://a.test/", &["http://b.test/"]);
    let ws = f.ws();
    f.open_in("s1", &ws, PUBLIC).await.expect_err("blocked");
    f.event(|event| {
        matches!(
            event,
            PageEvent::Status {
                phase: BrowserPhase::Failed,
                ..
            }
        )
    })
    .await;
}

/// The engine runs these on its tasks.
#[tokio::test]
async fn futures_of_the_manager_can_move_between_threads() {
    fn send<T: Send>(_: T) {}
    let f = Fixture::new();
    let (m, ws, target) = (&f.manager, f.ws(), page(LOCAL));
    let target_origin = target.origin.clone();
    send(m.open("s1", &ws, &target, false));
    send(m.act("s1", &target_origin, PageAction::Snapshot));
    send(m.user_input("s1", BrowserInput::Reload));
    send(m.set_takeover("s1", true));
    send(m.watch("s1", true));
    send(m.close("s1"));
    send(m.close_all());
    send(m.clear_profile(&ws));
}

#[tokio::test]
async fn popups_downloads_dialogs_and_file_choosers_are_refused() {
    let f = Fixture::new();
    f.open("s1", LOCAL).await;
    let browser = f.browser();
    let params = |method: &str| {
        browser
            .calls()
            .into_iter()
            .find(|call| call.method == method)
            .unwrap_or_else(|| panic!("{method}"))
            .params
    };
    assert_eq!(
        params("Browser.setDownloadBehavior"),
        json!({ "behavior": "deny" })
    );
    assert_eq!(
        params("Browser.grantPermissions"),
        json!({ "permissions": [] })
    );
    assert_eq!(
        params("Page.setInterceptFileChooserDialog"),
        json!({ "enabled": true, "cancel": true })
    );
    assert_eq!(
        params("Target.setAutoAttach"),
        json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true })
    );

    let session = browser.page_session(0);
    browser.event(
        Some(&session),
        "Page.javascriptDialogOpening",
        json!({ "type": "alert", "message": "hello" }),
    );
    browser.wait_count("Page.handleJavaScriptDialog", 1).await;
    assert_eq!(
        params("Page.handleJavaScriptDialog"),
        json!({ "accept": false })
    );

    let resumed = browser.count("Runtime.runIfWaitingForDebugger");
    let mut popup = attached("popup", "popup-session", "page", Some("target-1"));
    browser.event(None, "Target.attachedToTarget", popup["params"].take());
    browser.wait_count("Target.closeTarget", 1).await;
    assert_eq!(params("Target.closeTarget"), json!({ "targetId": "popup" }));
    assert_eq!(browser.count("Runtime.runIfWaitingForDebugger"), resumed);
}

#[tokio::test(start_paused = true)]
async fn frames_only_while_watched_and_not_faster_than_80_ms() {
    let mut f = Fixture::new();
    f.open("s1", LOCAL).await;
    let browser = f.browser();
    assert_eq!(browser.count("Page.startScreencast"), 0);

    f.manager.watch("s1", true).await;
    browser.wait_count("Page.screencastFrameAck", 5).await;
    let acks: Vec<Instant> = browser
        .calls()
        .into_iter()
        .filter(|call| call.method == "Page.screencastFrameAck")
        .map(|call| call.at)
        .collect();
    for pair in acks.windows(2) {
        assert!(pair[1] - pair[0] >= Duration::from_millis(80), "{:?}", pair);
    }
    let frame = f
        .event(|event| matches!(event, PageEvent::Frame { .. }))
        .await;
    let PageEvent::Frame {
        frame_seq,
        width,
        height,
        ..
    } = frame
    else {
        unreachable!()
    };
    assert_eq!((frame_seq, width, height), (1, 1280, 800));

    f.manager.watch("s1", false).await;
    assert_eq!(browser.count("Page.stopScreencast"), 1);
}

#[tokio::test(start_paused = true)]
async fn a_large_frame_is_dropped_but_acknowledged() {
    // A 2 megapixel picture full of text takes about 850 KiB.
    for (kib, shown) in [(900, true), (1100, false)] {
        let mut f = Fixture::new();
        f.open("s1", LOCAL).await;
        let browser = f.browser();
        browser.frame_bytes(kib * 1024);
        f.manager.watch("s1", true).await;
        browser.wait_count("Page.screencastFrameAck", 3).await;
        let mut frames = 0;
        while let Ok(event) = f.events.try_recv() {
            frames += usize::from(matches!(event, PageEvent::Frame { .. }));
        }
        assert_eq!(frames > 0, shown, "{kib} KiB");
    }
}

#[tokio::test]
async fn the_live_view_recovers_when_frames_are_dropped() {
    let f = Fixture::new();
    f.open("s1", LOCAL).await;
    let browser = f.browser();
    f.manager.watch("s1", true).await;
    browser.wait_count("Page.screencastFrameAck", 1).await;
    assert_eq!(browser.count("Page.startScreencast"), 1);

    // More frames at once than the client can queue: the rest are never acknowledged.
    let session = browser.page_session(0);
    browser.flood(&session, 3000);
    browser.wait_count("Page.startScreencast", 2).await;
    assert!(browser.client.dropped_events() > 0);
    assert!(browser.count("Page.stopScreencast") >= 1);
}

#[tokio::test]
async fn a_dead_browser_reports_closed_and_can_start_again() {
    let mut f = Fixture::new();
    f.open("s1", LOCAL).await;
    f.browser().die();
    f.event(is_closed_status).await;
    assert!(f.manager.origin("s1").is_none());

    f.open("s1", LOCAL).await;
    assert_eq!(f.launcher.launches(), 2);
}

#[tokio::test(start_paused = true)]
async fn no_first_reply_is_a_launch_error() {
    let f = Fixture::new();
    f.launcher.silent.store(true, Ordering::SeqCst);
    let ws = f.ws();
    let err = f.open_in("s1", &ws, LOCAL).await.expect_err("silent");
    assert!(matches!(err, BrowserError::Launch(_)), "{err}");
    assert!(err.to_string().contains("in use"), "{err}");
}

#[tokio::test(start_paused = true)]
async fn idle_browsers_close_after_10_minutes() {
    let mut f = Fixture::new();
    f.open("s1", LOCAL).await;
    f.manager.watch("s1", true).await;
    tokio::time::sleep(Duration::from_secs(1500)).await;
    assert!(f.manager.origin("s1").is_some(), "a watcher keeps it open");

    f.manager.watch("s1", false).await;
    let start = Instant::now();
    // Virtual time.
    f.event_within(Duration::from_secs(3600), is_closed_status)
        .await;
    let waited = start.elapsed();
    assert!(waited >= Duration::from_secs(599), "{waited:?}");
    assert!(waited <= Duration::from_secs(1200), "{waited:?}");
    f.browser().wait_count("Browser.close", 1).await;
}

#[tokio::test]
async fn closing_the_last_page_closes_the_browser() {
    let f = Fixture::new();
    local_server(&f).await;
    f.open("s1", LOCAL).await;
    f.open("s2", LOCAL).await;
    timeout(WAIT, f.manager.close("s1")).await.expect("close");
    let browser = f.browser();
    assert_eq!(browser.count("Target.closeTarget"), 1);
    assert_eq!(browser.count("Browser.close"), 0);
    timeout(WAIT, f.manager.close("s2")).await.expect("close");
    assert_eq!(browser.count("Browser.close"), 1);
}

#[tokio::test]
async fn an_ephemeral_profile_is_deleted_at_close() {
    let f = Fixture::new();
    f.manager.set_options(BrowserOptions {
        executable: Some(f.dir.path().join("fake-browser")),
        ephemeral: true,
        ..BrowserOptions::default()
    });
    f.open("s1", LOCAL).await;
    let profile = f.browser().spec.profile_dir.clone();
    assert!(profile.is_dir());
    timeout(WAIT, f.manager.close_all()).await.expect("close");
    assert!(!profile.exists());
}

fn link_dir(link: &Path, target: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).expect("symlink");
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .status()
            .expect("mklink");
        assert!(status.success());
    }
}

#[tokio::test]
async fn clear_profile_refuses_while_running_and_stays_in_the_browser_folder() {
    let f = Fixture::new();
    let ws = f.ws();
    f.open("s1", LOCAL).await;
    let profile = f.browser().spec.profile_dir.clone();
    let err = timeout(WAIT, f.manager.clear_profile(&ws))
        .await
        .expect("timeout")
        .expect_err("running");
    assert!(matches!(err, BrowserError::Refused(_)), "{err}");
    timeout(WAIT, f.manager.close_all()).await.expect("close");

    let outside = f.dir.path().join("outside");
    std::fs::create_dir_all(&outside).expect("outside");
    std::fs::write(outside.join("keep"), "keep").expect("write");
    std::fs::write(profile.join("cookies"), "12345").expect("write");
    // A file that another program holds open makes the deletion fail, and say so.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(profile.join("cookies"))
            .expect("lock");
        let err = timeout(WAIT, f.manager.clear_profile(&ws))
            .await
            .expect("timeout")
            .expect_err("locked");
        assert!(matches!(err, BrowserError::Refused(_)), "{err}");
        drop(held);
    }
    link_dir(&profile.join("link"), &outside);
    assert_eq!(f.manager.profile_bytes(&ws), Some(5));
    let freed = timeout(WAIT, f.manager.clear_profile(&ws))
        .await
        .expect("timeout")
        .expect("clear");
    assert_eq!(freed, 5);
    assert!(!profile.exists());
    assert!(outside.join("keep").exists());

    // A profile folder that leads somewhere else is left alone.
    link_dir(&profile, &outside);
    let err = timeout(WAIT, f.manager.clear_profile(&ws))
        .await
        .expect("timeout")
        .expect_err("link");
    assert!(matches!(err, BrowserError::Refused(_)), "{err}");
    assert!(outside.join("keep").exists());
}

#[tokio::test(start_paused = true)]
async fn a_missing_load_event_returns_after_15_seconds_as_loading() {
    let f = Fixture::new();
    f.open("s1", "about:blank").await;
    f.browser().no_load_event();
    let ws = f.ws();
    let target = page(LOCAL);
    let start = Instant::now();
    let result = timeout(WAIT, f.manager.open("s1", &ws, &target, false))
        .await
        .expect("timeout")
        .expect("open");
    assert!(result.loading);
    assert_eq!(start.elapsed(), Duration::from_secs(15));
}

#[tokio::test]
async fn errors_are_attached_and_secrets_stay_out_of_debug_output() {
    let f = Fixture::new();
    f.open("s1", LOCAL).await;
    let browser = f.browser();
    browser.before_reply(
        "Page.navigate",
        vec![support::fake_cdp::event(
            Some(&browser.page_session(0)),
            "Runtime.exceptionThrown",
            json!({ "exceptionDetails": { "text": "boom" } }),
        )],
    );
    let ws = f.ws();
    let target = page("http://localhost:3000/?token=hunter2");
    let result = timeout(WAIT, f.manager.open("s1", &ws, &target, false))
        .await
        .expect("timeout")
        .expect("open");
    assert!(!result.url.contains("hunter2"), "{}", result.url);
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    let typed = PageAction::Type {
        r#ref: 7,
        text: "hunter2".into(),
        submit: false,
    };
    assert!(!format!("{typed:?}").contains("hunter2"));
}

#[tokio::test]
async fn logs_of_another_origin_are_gone() {
    const NEXT: &str = "http://b.test/";
    let f = Fixture::new();
    f.open("s1", PUBLIC).await;
    let browser = f.browser();
    let session = browser.page_session(0);
    let send = |method: &str, params: Value| {
        browser.send(support::fake_cdp::event(Some(&session), method, params));
    };
    // Acts on the page at `url` until `done` accepts the text.
    let read = async |url: &str, action: PageAction, done: &dyn Fn(&str) -> bool| {
        timeout(WAIT, async {
            loop {
                if let Ok(result) = f.act(url, action.clone()).await
                    && done(&result)
                {
                    return result;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the log in time")
    };
    send(
        "Runtime.exceptionThrown",
        json!({ "exceptionDetails": { "text": "private note" } }),
    );
    send(
        "Network.responseReceived",
        json!({ "response": { "url": "http://a.test/account", "status": 500 } }),
    );
    // A document answers before it is shown.
    send(
        "Network.responseReceived",
        json!({ "response": { "url": NEXT, "status": 404 } }),
    );
    read(PUBLIC, PageAction::Console, &|text| {
        text.contains("private note")
    })
    .await;

    browser.commit(&session, NEXT);
    let console = read(NEXT, PageAction::Console, &|_| true).await;
    assert_eq!(console, "");
    let requests = read(NEXT, PageAction::Requests, &|_| true).await;
    assert!(requests.contains("404"), "{requests}");
    assert!(!requests.contains("account"), "{requests}");
}

/// Needs an installed browser and the built `zeal` program.
#[tokio::test]
#[ignore = "needs an installed browser; set ZEAL_HOST_EXE to the built zeal program"]
async fn real_browser_smoke() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use zeal_browser::host::ProcessCallbacks;
    use zeal_browser::manager::ProcessLauncher;

    let host_exe = PathBuf::from(std::env::var_os("ZEAL_HOST_EXE").expect("ZEAL_HOST_EXE"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    let url = format!("http://{address}/");
    // The same server under another origin.
    let download = format!("http://localhost:{}/export.csv", address.port());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let download = download.clone();
            tokio::spawn(async move {
                let mut request = [0u8; 4096];
                let read = stream.read(&mut request).await.unwrap_or(0);
                let (kind, body) = if request[..read].windows(11).any(|w| w == b"/export.csv") {
                    (
                        "text/csv\r\nContent-Disposition: attachment",
                        "a,b".to_string(),
                    )
                } else {
                    (
                        "text/html",
                        format!(
                            "<title>Smoke</title><button>Send</button><input aria-label=Name>\
                             <a href='{download}'>Export</a>"
                        ),
                    )
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes()).await;
            });
        }
    });

    let dir = TempDir::new().expect("tempdir");
    let launcher = ProcessLauncher {
        host_exe,
        callbacks: ProcessCallbacks {
            on_spawn: Arc::new(|_| {}),
            on_exit: Arc::new(|_| {}),
        },
    };
    let (tx, mut events) = mpsc::channel(32);
    let manager = BrowserManager::new(dir.path().join("state"), Arc::new(launcher), tx);
    let target = page(&url);
    let opened = timeout(WAIT, manager.open("s1", dir.path(), &target, false))
        .await
        .expect("timeout")
        .expect("open");
    assert_eq!(opened.title, "Smoke");
    let snapshot = timeout(
        WAIT,
        manager.act("s1", &target.origin, PageAction::Snapshot),
    )
    .await
    .expect("timeout")
    .expect("snapshot");
    let reference = |name: &str| -> i64 {
        snapshot
            .text
            .lines()
            .find(|line| line.contains(name))
            .and_then(|line| line.split("[ref=").nth(1))
            .and_then(|rest| rest.split(']').next())
            .and_then(|number| number.parse().ok())
            .unwrap_or_else(|| panic!("no {name} in {}", snapshot.text))
    };
    timeout(
        WAIT,
        manager.act(
            "s1",
            &target.origin,
            PageAction::Click {
                r#ref: reference("button \"Send\""),
            },
        ),
    )
    .await
    .expect("timeout")
    .expect("click");
    // A download from another origin is refused, and the page stays usable.
    timeout(
        WAIT,
        manager.act(
            "s1",
            &target.origin,
            PageAction::Click {
                r#ref: reference("link \"Export\""),
            },
        ),
    )
    .await
    .expect("timeout")
    .expect("click on a download");
    timeout(WAIT, async {
        loop {
            if let Some(PageEvent::Log { entry, .. }) = events.recv().await
                && entry.url.contains("/export.csv")
            {
                break;
            }
        }
    })
    .await
    .expect("the end of the download");
    timeout(
        WAIT,
        manager.act("s1", &target.origin, PageAction::Snapshot),
    )
    .await
    .expect("timeout")
    .expect("snapshot after a download");
    let script = PageAction::Eval {
        expression: "document.title".into(),
    };
    let value = timeout(WAIT, manager.act("s1", &target.origin, script))
        .await
        .expect("timeout")
        .expect("eval");
    assert_eq!(value.text, "\"Smoke\"");
    manager.watch("s1", true).await;
    timeout(WAIT, async {
        loop {
            if let Some(PageEvent::Frame { .. }) = events.recv().await {
                break;
            }
        }
    })
    .await
    .expect("a frame");

    // Zoom: the frames take the zoomed size, and a click near the edge still hits.
    let edge = PageAction::Eval {
        expression: "const b = document.createElement('button'); \
                     b.style = 'position:fixed;right:2px;bottom:2px;width:20px;height:20px'; \
                     b.onclick = () => document.title = 'Hit'; document.body.append(b); 1"
            .into(),
    };
    timeout(WAIT, manager.act("s1", &target.origin, edge))
        .await
        .expect("timeout")
        .expect("add a button");
    manager.set_options(BrowserOptions {
        zoom_percent: 150,
        ..BrowserOptions::default()
    });
    timeout(WAIT, async {
        loop {
            if let Some(PageEvent::Frame { width, height, .. }) = events.recv().await
                && (width, height) == (853, 533)
            {
                break;
            }
        }
    })
    .await
    .expect("a zoomed frame");
    manager.set_takeover("s1", true).await.expect("take");
    for kind in [BrowserMouseKind::Down, BrowserMouseKind::Up] {
        let input = BrowserInput::Mouse {
            kind,
            x: 853 - 12,
            y: 533 - 12,
            click_count: 1,
            page: (853, 533),
        };
        timeout(WAIT, manager.user_input("s1", input))
            .await
            .expect("timeout")
            .expect("input");
    }
    manager.set_takeover("s1", false).await.expect("give");
    let script = PageAction::Eval {
        expression: "document.title".into(),
    };
    let value = timeout(WAIT, manager.act("s1", &target.origin, script))
        .await
        .expect("timeout")
        .expect("eval");
    assert_eq!(value.text, "\"Hit\"");

    // Pane resize: frames take the pane size, and clicking the corner button still hits.
    manager.set_options(BrowserOptions {
        zoom_percent: 100,
        ..BrowserOptions::default()
    });
    manager.resize("s1", 420, 900, 150);
    timeout(WAIT, async {
        loop {
            if let Some(PageEvent::Frame { width, height, .. }) = events.recv().await
                && width.abs_diff(420) <= 1
                && height.abs_diff(900) <= 1
            {
                break;
            }
        }
    })
    .await
    .expect("a resized frame");
    let reset = PageAction::Eval {
        expression: "document.title = 'Smoke'; 1".into(),
    };
    timeout(WAIT, manager.act("s1", &target.origin, reset))
        .await
        .expect("timeout")
        .expect("reset title");
    manager.set_takeover("s1", true).await.expect("take");
    for kind in [BrowserMouseKind::Down, BrowserMouseKind::Up] {
        let input = BrowserInput::Mouse {
            kind,
            x: 420 - 12,
            y: 900 - 12,
            click_count: 1,
            page: (420, 900),
        };
        timeout(WAIT, manager.user_input("s1", input))
            .await
            .expect("timeout")
            .expect("input");
    }
    manager.set_takeover("s1", false).await.expect("give");
    let script = PageAction::Eval {
        expression: "document.title".into(),
    };
    let value = timeout(WAIT, manager.act("s1", &target.origin, script))
        .await
        .expect("timeout")
        .expect("eval");
    assert_eq!(value.text, "\"Hit\"");
    timeout(WAIT, manager.close_all()).await.expect("close");
}

/// How a page can end without a request of Zeal.
const ENDS: [&str; 2] = ["Target.detachedFromTarget", "Inspector.targetCrashed"];

fn end_page(browser: &FakeBrowser, session: &str, event: &str) {
    if event == "Target.detachedFromTarget" {
        browser.event(None, event, json!({ "sessionId": session }));
    } else {
        browser.event(Some(session), event, json!({}));
    }
}

#[tokio::test]
async fn the_gate_stays_closed_until_the_workers_of_an_ended_public_page_are_stopped() {
    for event in ENDS {
        let mut f = Fixture::new();
        local_server(&f).await;
        f.open("s1", LOCAL).await;
        f.open("s2", PUBLIC).await;
        let browser = f.browser();
        let probe = f.launcher.probe_port.lock().expect("probe").expect("port");
        let gate = || probe_gate(browser.spec.proxy_port, probe);
        assert!(!gate().await);

        let stopped = browser.count("ServiceWorker.stopAllWorkers");
        browser.hold("ServiceWorker.stopAllWorkers");
        end_page(&browser, &browser.page_session(1), event);
        f.event(is_closed_status).await;
        browser
            .wait_count("ServiceWorker.stopAllWorkers", stopped + 1)
            .await;
        assert!(!gate().await, "{event}: a worker may still run");

        browser.release("ServiceWorker.stopAllWorkers");
        timeout(WAIT, async {
            while !gate().await {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the gate opens");
    }
}

#[tokio::test]
async fn the_gate_stays_closed_until_a_closed_page_is_gone() {
    let f = Fixture::new();
    local_server(&f).await;
    f.open("s1", LOCAL).await;
    f.open("s2", PUBLIC).await;
    let browser = f.browser();
    let probe = f.launcher.probe_port.lock().expect("probe").expect("port");
    browser.slow_close();
    let stopped = browser.count("ServiceWorker.stopAllWorkers");
    let manager = f.manager.clone();
    let closing = tokio::spawn(async move { manager.close("s2").await });
    browser.wait_count("Target.closeTarget", 1).await;
    // Whatever follows the reply to the command would show before the end of this.
    for _ in 0..3 {
        f.act(LOCAL, PageAction::Snapshot).await.expect("snapshot");
    }
    assert_eq!(browser.count("ServiceWorker.stopAllWorkers"), stopped);
    assert!(!probe_gate(browser.spec.proxy_port, probe).await);

    end_page(&browser, &browser.page_session(1), ENDS[0]);
    timeout(WAIT, closing)
        .await
        .expect("timeout")
        .expect("close");
    assert!(probe_gate(browser.spec.proxy_port, probe).await);
}

#[tokio::test]
async fn the_browser_ends_with_its_last_page_however_that_ends() {
    for event in ENDS {
        let f = Fixture::new();
        f.open("s1", PUBLIC).await;
        let browser = f.browser();
        end_page(&browser, &browser.page_session(0), event);
        browser.wait_count("Browser.close", 1).await;
        f.open("s1", LOCAL).await;
        assert_eq!(f.launcher.launches(), 2, "{event}");
    }
}

#[tokio::test]
async fn closing_a_page_that_crashed_meanwhile_leaves_the_other_sessions_browser() {
    let mut f = Fixture::new();
    for session in ["s1", "s2", "s3"] {
        f.open(session, LOCAL).await;
    }
    let browser = f.browser();
    browser.slow_close();
    // The close of the third page holds the turn that the close of the first one waits for.
    let manager = f.manager.clone();
    let third = tokio::spawn(async move { manager.close("s3").await });
    browser.wait_count("Target.closeTarget", 1).await;
    f.manager.set_takeover("s1", true).await.expect("take");
    let manager = f.manager.clone();
    let first = tokio::spawn(async move { manager.close("s1").await });
    while f.manager.has_user_control("s1") {
        tokio::task::yield_now().await;
    }
    end_page(&browser, &browser.page_session(0), ENDS[1]);
    f.event(|event| {
        matches!(event, PageEvent::Status { session_id, phase: BrowserPhase::Closed, .. }
            if session_id == "s1")
    })
    .await;

    end_page(&browser, &browser.page_session(2), ENDS[0]);
    for closing in [third, first] {
        timeout(WAIT, closing)
            .await
            .expect("close timeout")
            .expect("close");
    }
    assert_eq!(browser.count("Browser.close"), 0);
    assert!(f.manager.origin("s2").is_some());
}

#[tokio::test]
async fn a_script_runs_only_in_the_document_that_was_checked() {
    let f = Fixture::new();
    f.open("s1", PUBLIC).await;
    let browser = f.browser();
    let eval = || PageAction::Eval {
        expression: "1".into(),
    };
    assert_eq!(f.act(PUBLIC, eval()).await.expect("eval"), "42");

    // The page moves between the check and the call.
    browser.move_after(
        "Page.getFrameTree",
        &browser.page_session(0),
        "http://b.test/",
    );
    f.act(PUBLIC, eval()).await.expect_err("moved");
    assert_eq!(browser.evaluated(), [PUBLIC]);
}

fn says_how_to_open_local_pages(event: &PageEvent) -> bool {
    matches!(event, PageEvent::Status { session_id, message: Some(message), .. }
        if session_id == "s1" && message.contains("close the browser"))
}

async fn local_pages_are_explained(f: &mut Fixture) {
    f.event(says_how_to_open_local_pages).await;
    let ws = f.ws();
    let err = f.open_in("s1", &ws, LOCAL).await.expect_err("closed");
    assert!(err.to_string().contains("close the browser"), "{err}");
}

#[tokio::test(start_paused = true)]
async fn a_page_that_does_not_close_is_reported_with_what_helps() {
    let mut f = Fixture::new();
    f.open("s1", LOCAL).await;
    f.open("s2", PUBLIC).await;
    f.browser().slow_close();
    timeout(WAIT, f.manager.close("s2")).await.expect("close");
    local_pages_are_explained(&mut f).await;
}

#[tokio::test]
async fn workers_that_cannot_be_stopped_are_reported_with_what_helps() {
    let mut f = Fixture::new();
    f.open("s1", LOCAL).await;
    f.open("s2", PUBLIC).await;
    f.browser().fail("ServiceWorker.stopAllWorkers");
    timeout(WAIT, f.manager.close("s2")).await.expect("close");
    local_pages_are_explained(&mut f).await;
}

#[test]
fn urls_inside_a_log_message_lose_their_query() {
    let mut log = zeal_browser::logs::PageLog::new();
    let mut text = |message: &str| {
        log.push(
            zeal_protocol::BrowserLogKind::Console,
            "error",
            message,
            "",
            None,
        )
        .text
    };
    assert_eq!(
        text("Access to fetch at 'http://a.test/x?token=hunter2' from origin 'http://b.test'"),
        "Access to fetch at 'http://a.test/x?…' from origin 'http://b.test'"
    );
    for message in [
        "failed: wss://a.test/live#hunter2",
        "(at https://user:hunter2@a.test/app.js:3:1)",
        "blob:http://a.test/?k=hunter2 and http://b.test/?k=hunter2\nnext",
        "\"http://a.test/?q='hunter2\"",
    ] {
        let clean = text(message);
        assert!(!clean.contains("hunter2"), "{clean}");
        assert!(clean.contains(".test"), "{clean}");
    }
    // A very long query takes the place of its own only.
    let long = format!("http://a.test/?q={} done", "x".repeat(3000));
    assert_eq!(text(&long), "http://a.test/?… done");
}
