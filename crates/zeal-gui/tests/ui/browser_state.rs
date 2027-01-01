//! Headless tests of the Browser tab: its state, the watching of pages and the input of
//! the user.

use base64::Engine as _;
use std::time::{Duration, Instant};
use zeal_core::LinkTarget;
use zeal_gui::actions::{InputFocus, KeyTarget, commands_for_right_tab, commands_for_session};
use zeal_gui::browser_model::{
    AddressEntry, BrowserDisplayState, BrowserSubTab, BrowserView, DEFAULT_BROWSER_HOME_URL,
    MAX_FRAME_BYTES, complete_url, from_page_point, key_to_input, pane_size, parse_address,
    to_page_point,
};
use zeal_gui::right_pane::RightPaneTab;
use zeal_gui::state::{GuiState, WebLinkAction};
use zeal_protocol::{
    BrowserInput, BrowserKey, BrowserLogEntry, BrowserLogKind, BrowserMouseKind, BrowserPhase,
    ClientCommand, EventEnvelope, SecretText, ServerEvent,
};

fn state() -> GuiState {
    let mut state = GuiState::new("C:/work".to_string());
    state.select_session("s1".to_string());
    state
}

/// A state whose Browser tab is visible.
fn browsing() -> GuiState {
    let mut state = state();
    state.right_pane_open = true;
    state.right_pane.open_tab(RightPaneTab::Browser);
    state
}

fn status_event(session: &str, phase: BrowserPhase, url: &str, taken_over: bool) -> ServerEvent {
    ServerEvent::BrowserStatus {
        session_id: session.to_string(),
        phase,
        url: url.into(),
        title: "A page".into(),
        taken_over,
        message: None,
        click: None,
    }
}

fn apply(state: &mut GuiState, session: &str, event: ServerEvent) {
    state.apply_event(EventEnvelope {
        session_id: session.to_string(),
        seq: 0,
        event,
    });
}

fn status(state: &mut GuiState, taken_over: bool) {
    let event = status_event(
        "s1",
        BrowserPhase::Ready,
        "http://localhost:3000/",
        taken_over,
    );
    apply(state, "s1", event);
}

/// The smallest bytes that pass for a JPEG of this size.
fn jpeg(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08];
    bytes.extend(height.to_be_bytes());
    bytes.extend(width.to_be_bytes());
    bytes.extend([0x01, 0x01, 0x11, 0x00, 0xFF, 0xD9]);
    bytes
}

fn frame_of(seq: u64, data: &str) -> ServerEvent {
    ServerEvent::BrowserFrame {
        session_id: "s1".to_string(),
        frame_seq: seq,
        width: 1280,
        height: 800,
        data: data.into(),
    }
}

fn frame(seq: u64, bytes: &[u8]) -> ServerEvent {
    frame_of(
        seq,
        &base64::engine::general_purpose::STANDARD.encode(bytes),
    )
}

fn log(kind: BrowserLogKind, text: &str) -> ServerEvent {
    ServerEvent::BrowserConsoleEvent {
        session_id: "s1".to_string(),
        entry: BrowserLogEntry {
            seq: 1,
            kind,
            level: "error".to_string(),
            text: text.to_string(),
            url: "http://localhost/app.js".to_string(),
            status: None,
        },
    }
}

fn watch(session: &str, on: bool) -> ClientCommand {
    ClientCommand::WatchBrowser {
        session_id: session.to_string(),
        watch: on,
    }
}

fn info() -> ClientCommand {
    ClientCommand::GetBrowserInfo {
        workspace_root: None,
    }
}

fn resize(session: &str, width: u32, height: u32, scale_percent: u16) -> ClientCommand {
    ClientCommand::ResizeBrowser {
        session_id: session.to_string(),
        width,
        height,
        scale_percent,
    }
}

#[test]
fn frames_replace_each_other_and_old_ones_are_ignored() {
    let mut view = BrowserView::default();
    assert!(view.apply(&frame(2, &jpeg(1280, 800))));
    assert!(view.apply(&frame(3, &jpeg(640, 400))));
    assert!(!view.apply(&frame(3, &jpeg(1280, 800))));
    assert!(!view.apply(&frame(1, &jpeg(1280, 800))));
    let shown = view.frame.as_ref().expect("frame");
    assert_eq!((shown.seq, shown.width, shown.height), (3, 1280, 800));
    assert_eq!(*shown.jpeg, jpeg(640, 400));

    // A closed page has no picture, and the next page counts its frames from the start.
    view.apply(&status_event("s1", BrowserPhase::Closed, "", false));
    assert!(view.frame.is_none());
    assert!(view.apply(&frame(1, &jpeg(1280, 800))));
}

#[test]
fn a_bad_frame_keeps_the_last_picture() {
    let mut view = BrowserView::default();
    assert!(view.apply(&frame(1, &jpeg(1280, 800))));
    let mut huge = jpeg(1280, 800);
    huge.resize(MAX_FRAME_BYTES, 0);
    huge.extend([0xFF, 0xD9]);
    let cut = jpeg(1280, 800)[..8].to_vec();
    for bad in [
        frame_of(2, "not base64!"),
        frame(3, b"PNG, not JPEG"),
        frame(4, &cut),
        frame(5, &jpeg(60_000, 60_000)),
        frame(6, &jpeg(0, 800)),
        frame(7, &huge),
        frame(8, &[]),
    ] {
        assert!(!view.apply(&bad));
    }
    assert_eq!(view.frame.as_ref().map(|shown| shown.seq), Some(1));
}

#[test]
fn logs_keep_200_entries() {
    let mut view = BrowserView::default();
    for index in 0..250 {
        view.apply(&log(BrowserLogKind::Console, &format!("line {index}")));
        view.apply(&log(BrowserLogKind::Request, &format!("GET {index}")));
    }
    view.apply(&log(BrowserLogKind::Exception, &"x\u{202E}\n".repeat(2000)));
    assert_eq!(view.console.len(), 200);
    assert_eq!(view.requests.len(), 200);
    assert_eq!(
        view.console.front().map(|e| e.text.as_str()),
        Some("line 51")
    );
    assert_eq!(
        view.requests.back().map(|e| e.text.as_str()),
        Some("GET 249")
    );
    let long = &view.console.back().expect("entry").text;
    assert!(long.chars().count() <= 500);
    assert!(!long.contains(['\n', '\u{202E}']));
}

#[test]
fn texts_of_pages_are_bounded_and_not_printed() {
    let mut view = BrowserView::default();
    view.apply(&ServerEvent::BrowserStatus {
        session_id: "s1".to_string(),
        phase: BrowserPhase::Ready,
        url: "http://localhost/secret-path".into(),
        title: SecretText::new("secret-title\n".repeat(100)),
        taken_over: false,
        message: Some("secret-message".repeat(100)),
        click: None,
    });
    view.apply(&log(BrowserLogKind::Console, "secret-log"));
    view.address_type("secret-typed");
    assert!(view.title.chars().count() <= 200);
    assert!(!view.title.contains('\n'));
    assert!(
        view.message
            .as_ref()
            .is_some_and(|m| m.chars().count() <= 500)
    );
    let printed = format!("{view:?}");
    assert!(!printed.contains("secret"), "{printed}");
}

#[test]
fn points_are_mapped_inside_the_letterbox() {
    // A wide page in a square pane: bars above and below.
    let pane = (100.0, 50.0, 640.0, 640.0);
    let page = (1280, 800);
    assert_eq!(to_page_point(pane, page, (100.0, 170.0)), Some((0, 0)));
    assert_eq!(to_page_point(pane, page, (420.0, 370.0)), Some((640, 400)));
    assert_eq!(to_page_point(pane, page, (739.9, 569.9)), Some((1279, 799)));
    for outside in [
        (99.0, 370.0),
        (740.0, 370.0),
        (420.0, 169.0),
        (420.0, 570.0),
    ] {
        assert_eq!(to_page_point(pane, page, outside), None, "{outside:?}");
    }
    // A mobile page in a wide pane: bars left and right.
    let pane = (0.0, 0.0, 1000.0, 422.0);
    assert_eq!(to_page_point(pane, (390, 844), (402.5, 0.0)), Some((0, 0)));
    assert_eq!(
        to_page_point(pane, (390, 844), (500.0, 211.0)),
        Some((195, 422))
    );
    assert_eq!(to_page_point(pane, (390, 844), (300.0, 211.0)), None);
    assert_eq!(to_page_point(pane, (390, 844), (700.0, 211.0)), None);
    // The pages of 150 % and 50 % zoom.
    for page in [(853, 533), (2560, 1600)] {
        for point in [(0, 0), (page.0 as i32 - 1, page.1 as i32 - 1)] {
            let pane = (0.0, 0.0, 640.0, 400.0);
            let at = from_page_point(pane, page, point).expect("on screen");
            assert_eq!(to_page_point(pane, page, at), Some(point), "{page:?}");
        }
    }
    assert_eq!(to_page_point((0.0, 0.0, 0.0, 0.0), page, (0.0, 0.0)), None);
    assert_eq!(to_page_point(pane, (0, 0), (500.0, 211.0)), None);
}

#[test]
fn a_click_of_the_agent_is_marked_where_the_page_shows_it() {
    for (pane, page) in [
        ((100.0, 50.0, 640.0, 640.0), (1280, 800)),
        ((0.0, 0.0, 1000.0, 422.0), (390, 844)),
    ] {
        for point in [(0, 0), (195, 422), (389, 799)] {
            let at = from_page_point(pane, page, point).expect("on the page");
            assert_eq!(to_page_point(pane, page, at), Some(point));
        }
        for outside in [(-1, 0), (0, -1), (1280, 0), (0, 844)] {
            assert_eq!(from_page_point(pane, page, outside), None, "{outside:?}");
        }
    }
    assert_eq!(
        from_page_point((0.0, 0.0, 0.0, 0.0), (10, 10), (1, 1)),
        None
    );
    assert_eq!(from_page_point((0.0, 0.0, 9.0, 9.0), (0, 0), (0, 0)), None);

    let mut view = BrowserView::default();
    let mut event = status_event("s1", BrowserPhase::Ready, "http://localhost/", false);
    if let ServerEvent::BrowserStatus { click, .. } = &mut event {
        *click = Some((3, 4));
    }
    view.apply(&event);
    assert_eq!(view.click, Some((3, 4)));
    // A frame of another size clears the old click mark.
    view.apply(&frame(1, &jpeg(1280, 800)));
    assert_eq!(view.click, Some((3, 4)));
    view.apply(&ServerEvent::BrowserFrame {
        session_id: "s1".to_string(),
        frame_seq: 2,
        width: 640,
        height: 480,
        data: base64::engine::general_purpose::STANDARD
            .encode(jpeg(640, 480))
            .into(),
    });
    assert_eq!(view.click, None);
    view.apply(&status_event(
        "s1",
        BrowserPhase::Loading,
        "http://localhost/",
        false,
    ));
    assert_eq!(view.click, None);
}

#[test]
fn pane_size_floors_and_rejects_unusable_areas() {
    assert_eq!(pane_size(0.0, 500.0, 1.0), None);
    assert_eq!(pane_size(500.0, 0.9, 1.0), None);
    assert_eq!(pane_size(f32::NAN, 500.0, 1.0), None);
    assert_eq!(pane_size(500.0, 500.0, f32::INFINITY), None);
    assert_eq!(pane_size(500.0, 500.0, 0.0), None);
    assert_eq!(pane_size(640.8, 480.2, 1.25), Some((640, 480, 125)));
    assert_eq!(pane_size(800.0, 600.0, 1.5), Some((800, 600, 150)));
}

#[test]
fn keys_become_input() {
    let text = |value: &str| Some(BrowserInput::Text { text: value.into() });
    let named = |key, shift| Some(BrowserInput::Key { key, shift });
    assert_eq!(key_to_input("a", Some("a"), false, false), text("a"));
    assert_eq!(key_to_input("a", Some("A"), false, true), text("A"));
    assert_eq!(key_to_input("space", Some(" "), false, false), text(" "));
    assert_eq!(
        key_to_input("enter", None, false, false),
        named(BrowserKey::Enter, false)
    );
    assert_eq!(
        key_to_input("tab", None, false, true),
        named(BrowserKey::Tab, true)
    );
    assert_eq!(
        key_to_input("pagedown", None, false, false),
        named(BrowserKey::PageDown, false)
    );
    assert_eq!(
        key_to_input("a", None, true, false),
        named(BrowserKey::SelectAll, false)
    );
    // Paste is handled with the clipboard, and other shortcuts do nothing.
    assert_eq!(key_to_input("v", Some("v"), true, false), None);
    assert_eq!(key_to_input("k", None, true, false), None);
    assert_eq!(key_to_input("shift", None, false, true), None);
    assert_eq!(key_to_input("f5", None, false, false), None);
}

#[test]
fn watching_starts_and_stops_with_the_visible_tab() {
    let mut state = state();
    state.browser_pane = Some((640, 480, 125));
    // A hidden tab sends nothing.
    assert!(state.sync_browser_watch().is_empty());
    state.right_pane_open = true;
    state.right_pane.open_tab(RightPaneTab::Browser);
    assert_eq!(
        state.sync_browser_watch(),
        vec![resize("s1", 640, 480, 125), watch("s1", true), info()]
    );
    assert!(state.sync_browser_watch().is_empty());

    // A new pane size sends only the resize.
    state.browser_pane = Some((800, 600, 150));
    assert_eq!(
        state.sync_browser_watch(),
        vec![resize("s1", 800, 600, 150)]
    );
    assert!(state.sync_browser_watch().is_empty());

    // Another tab, the launcher and a closed pane stop it.
    state.right_pane.open_tab(RightPaneTab::Files);
    assert_eq!(state.sync_browser_watch(), vec![watch("s1", false)]);
    state.right_pane.open_tab(RightPaneTab::Browser);
    assert_eq!(state.sync_browser_watch(), vec![watch("s1", true), info()]);
    state.right_pane.show_launcher();
    assert_eq!(state.sync_browser_watch(), vec![watch("s1", false)]);
    state.right_pane.open_tab(RightPaneTab::Browser);
    let _ = state.sync_browser_watch();
    state.toggle_right_pane();
    assert_eq!(state.sync_browser_watch(), vec![watch("s1", false)]);
    state.toggle_right_pane();
    assert_eq!(state.sync_browser_watch(), vec![watch("s1", true), info()]);

    // Settings cover the tab.
    state.settings.open = true;
    assert_eq!(state.sync_browser_watch(), vec![watch("s1", false)]);
    state.settings.open = false;
    let _ = state.sync_browser_watch();

    // Another session gets the resize before watch.
    state.select_session("s2".to_string());
    assert_eq!(
        state.sync_browser_watch(),
        vec![
            watch("s1", false),
            resize("s2", 800, 600, 150),
            watch("s2", true),
            info(),
        ]
    );

    // Without a connection nothing is sent, and the page is resized and watched again afterwards.
    state.disconnect("gone".to_string());
    assert!(state.sync_browser_watch().is_empty());
    state.disconnected = None;
    state.forget_browser();
    assert_eq!(
        state.sync_browser_watch(),
        vec![resize("s2", 800, 600, 150), watch("s2", true), info()]
    );

    // The window closes.
    assert_eq!(state.close_browser_watch(), vec![watch("s2", false)]);
    assert!(state.close_browser_watch().is_empty());
}

#[test]
fn browser_events_leave_the_session_alone() {
    let mut state = browsing();
    state.last_seq = 7;
    state.replaying = true;
    apply(&mut state, "s1", frame(1, &jpeg(1280, 800)));
    status(&mut state, false);
    assert_eq!((state.last_seq, state.replaying), (7, true));
    assert!(state.blocks.is_empty());
    assert!(state.right_pane.browser.frame.is_some());
    assert_eq!(state.right_pane.browser.phase, BrowserPhase::Ready);

    // Events of another session are not shown.
    let other = status_event("s2", BrowserPhase::Ready, "http://localhost/other", true);
    apply(&mut state, "s2", other);
    assert_eq!(state.right_pane.browser.url, "http://localhost:3000/");
    assert!(!state.right_pane.browser.taken_over);

    state.right_pane.browser.address_type("typed");
    state.select_session("s2".to_string());
    assert!(state.right_pane.browser.frame.is_none());
    assert!(state.right_pane.browser.url.is_empty());
    assert!(state.right_pane.browser.address_text().is_empty());
}

#[test]
fn input_reaches_the_visible_page_without_control_first() {
    let mut state = browsing();
    status(&mut state, false);
    apply(&mut state, "s1", frame(1, &jpeg(1280, 800)));
    state.input_focus = InputFocus::BrowserPage;
    let now = Instant::now();
    assert_eq!(state.key_target(), KeyTarget::BrowserPage);

    let down = BrowserInput::Mouse {
        kind: BrowserMouseKind::Down,
        x: 20,
        y: 30,
        click_count: 1,
        page: (1280, 800),
    };
    let wheel = BrowserInput::Wheel {
        x: 20,
        y: 30,
        dy: 80,
        page: (1280, 800),
    };
    let text = BrowserInput::Text { text: "hi".into() };
    let hover = BrowserInput::Mouse {
        kind: BrowserMouseKind::Move,
        x: 25,
        y: 35,
        click_count: 0,
        page: (1280, 800),
    };
    let drag = BrowserInput::Mouse {
        kind: BrowserMouseKind::Move,
        x: 40,
        y: 35,
        click_count: 1,
        page: (1280, 800),
    };

    for input in [down.clone(), wheel.clone(), text.clone(), drag.clone()] {
        assert_eq!(
            state.browser_input(input.clone()),
            Some(ClientCommand::BrowserUserInput {
                session_id: "s1".to_string(),
                input,
            })
        );
    }
    assert_eq!(
        state.browser_key("enter", None, false, false, false, now),
        Some(ClientCommand::BrowserUserInput {
            session_id: "s1".to_string(),
            input: BrowserInput::Key {
                key: BrowserKey::Enter,
                shift: false,
            },
        })
    );
    // Hover without control does nothing.
    assert_eq!(state.browser_input(hover), None);

    // A late status(false) must not steal keyboard focus away from the page.
    status(&mut state, false);
    assert_eq!(state.key_target(), KeyTarget::BrowserPage);

    // Files tab or Console sub-tab: the page does not take keys.
    state.right_pane.open_tab(RightPaneTab::Files);
    assert_ne!(state.key_target(), KeyTarget::BrowserPage);
    assert_eq!(state.browser_input(down.clone()), None);
    state.right_pane.open_tab(RightPaneTab::Browser);
    state.right_pane.browser.sub_tab = BrowserSubTab::Console;
    assert_ne!(state.key_target(), KeyTarget::BrowserPage);
    state.right_pane.browser.sub_tab = BrowserSubTab::Page;
    assert_eq!(state.key_target(), KeyTarget::BrowserPage);

    // Disconnected: nothing is sent.
    state.disconnect("gone".to_string());
    assert_eq!(state.browser_input(down.clone()), None);
    state.disconnected = None;

    // After forget_browser(), keys give None until a new frame arrives.
    state.forget_browser();
    assert_eq!(
        state.browser_key("a", Some("a"), false, false, false, now),
        None
    );
    apply(&mut state, "s1", frame(1, &jpeg(1280, 800)));
    assert!(
        state
            .browser_key("a", Some("a"), false, false, false, now)
            .is_some()
    );

    // Switching sessions returns focus to the composer and never sends to s1.
    state.select_session("s2".to_string());
    assert_eq!(state.input_focus, InputFocus::Composer);
    assert_eq!(state.browser_input(down), None);
}

#[test]
fn escape_twice_gives_control_back() {
    let mut state = browsing();
    status(&mut state, true);
    apply(&mut state, "s1", frame(1, &jpeg(1280, 800)));
    state.input_focus = InputFocus::BrowserPage;
    let start = Instant::now();
    let escape = Some(ClientCommand::BrowserUserInput {
        session_id: "s1".to_string(),
        input: BrowserInput::Key {
            key: BrowserKey::Escape,
            shift: false,
        },
    });
    let give_back = Some(ClientCommand::BrowserTakeover {
        session_id: "s1".to_string(),
        take: false,
    });
    let press = |state: &mut GuiState, key: &str, held, after| {
        let at = start + Duration::from_millis(after);
        state.browser_key(key, None, false, false, held, at)
    };
    assert_eq!(press(&mut state, "escape", false, 0), escape);
    // A held key is not a second press.
    assert_eq!(press(&mut state, "escape", true, 100), escape);
    assert_eq!(press(&mut state, "escape", false, 200), give_back);
    assert_eq!(state.input_focus, InputFocus::Composer);
    // Another key in between, or a long pause, starts again.
    assert_eq!(press(&mut state, "escape", false, 5000), escape);
    assert!(press(&mut state, "enter", false, 5100).is_some());
    assert_eq!(press(&mut state, "escape", false, 5200), escape);
    assert_eq!(press(&mut state, "escape", false, 9000), escape);
}

#[test]
fn the_address_bar_opens_what_was_typed() {
    let mut state = browsing();
    status(&mut state, false);
    state.focus_address();
    assert_eq!(state.key_target(), KeyTarget::BrowserAddress);
    assert_eq!(
        state.right_pane.browser.address_text(),
        "http://localhost:3000/"
    );
    // Nothing typed, nothing opened.
    assert_eq!(state.navigate_command(), None);

    state.focus_address();
    state.right_pane.browser.address_type("example.comx");
    state.right_pane.browser.address_backspace();
    assert_eq!(
        state.navigate_command(),
        Some(ClientCommand::BrowserNavigate {
            session_id: "s1".to_string(),
            url: "https://example.com".into(),
        })
    );
    assert_eq!(state.input_focus, InputFocus::Composer);
    assert_eq!(
        state.right_pane.browser.address_text(),
        "http://localhost:3000/"
    );
}

#[test]
fn typed_text_is_an_address_or_a_search() {
    let open = |url: &str| Some(AddressEntry::Open(url.into()));
    let search = |query: &str| Some(AddressEntry::Search(query.into()));
    for (typed, expected) in [
        ("  ", None),
        ("rust", search("rust")),
        (" rust lifetimes ", search("rust lifetimes")),
        ("what is c#?", search("what is c#?")),
        ("hello.", search("hello.")),
        ("example.com", open("https://example.com")),
        ("server:8080", open("https://server:8080")),
        ("intranet/x", open("https://intranet/x")),
        ("about:blank", open("about:blank")),
        ("http://a.test/a b", open("http://a.test/a b")),
        ("localhost:3000/a b", open("http://localhost:3000/a b")),
        ("192.168.0.1 admin", open("https://192.168.0.1 admin")),
        // Never searched: these are local or can hold credentials.
        ("C:\\Users\\me\\my notes", open("C:\\Users\\me\\my notes")),
        ("\\\\server\\share name", open("\\\\server\\share name")),
        ("/etc/pass wd", open("/etc/pass wd")),
        ("..\\secret file", open("..\\secret file")),
        ("user:pw@a.test", open("https://user:pw@a.test")),
        ("user:pw@a.test x", open("https://user:pw@a.test x")),
        ("javascript:alert(1)", open("https://javascript:alert(1)")),
        (
            "\"C:\\Users\\me\\My Docs\\tax 2025.pdf\"",
            open("C:\\Users\\me\\My Docs\\tax 2025.pdf"),
        ),
        (
            "file:/C:/Users/me/my notes",
            open("file:/C:/Users/me/my notes"),
        ),
        (
            "src\\private\\my notes.txt",
            open("src\\private\\my notes.txt"),
        ),
        ("%USERPROFILE%\\my notes", open("%USERPROFILE%\\my notes")),
        ("%USERPROFILE%/my notes", open("%USERPROFILE%/my notes")),
        ("user:pa ss@host.test", open("https://user:pa ss@host.test")),
        ("user:p/w@host x", open("https://user:p/w@host x")),
        ("https:/u:pw@h.test x", open("https:/u:pw@h.test x")),
        ("localhost.:3000/a b", open("http://localhost.:3000/a b")),
        ("server:8080/a b", open("https://server:8080/a b")),
        // A quoted phrase is searched as it was typed.
        ("\"exact phrase\"", search("\"exact phrase\"")),
    ] {
        assert_eq!(parse_address(typed), expected, "{typed:?}");
    }

    let mut state = browsing();
    state.focus_address();
    state.right_pane.browser.address_type("two words");
    let search = Some(ClientCommand::SearchBrowser {
        session_id: "s1".to_string(),
        query: "two words".into(),
    });
    assert_eq!(state.navigate_command(), search);
    // The daemon shows the search redacted; Retry searches again.
    let redacted = "https://www.google.com/search?…";
    let failed = status_event("s1", BrowserPhase::Failed, redacted, false);
    apply(&mut state, "s1", failed);
    assert_eq!(state.retry_browser_command(), search);
    assert_eq!(state.reload_browser_command(), search);
    // An open page is reloaded, not loaded from what the URL bar shows.
    let ready = status_event("s1", BrowserPhase::Ready, redacted, false);
    apply(&mut state, "s1", ready);
    let reload = Some(ClientCommand::BrowserUserInput {
        session_id: "s1".to_string(),
        input: BrowserInput::Reload,
    });
    assert_eq!(state.reload_browser_command(), reload);
    state.right_pane.browser.last_request = None;
    assert_eq!(state.retry_browser_command(), reload);
}

#[test]
fn only_opening_the_browser_asks_for_the_start_page() {
    let mut state = browsing();
    let mut commands = state.sync_browser_watch();
    commands.extend(commands_for_session(&mut state, "s1", 24, 80));
    commands.extend(commands_for_right_tab(
        &mut state,
        RightPaneTab::Browser,
        24,
        80,
    ));
    assert!(
        !commands
            .iter()
            .any(|command| matches!(command, ClientCommand::OpenBrowserTab { .. }))
    );
}

#[test]
fn web_links_open_where_the_settings_say() {
    let link = "https://github.com/a/b/pull/1";
    let mut state = state();
    assert_eq!(
        state.web_link_action(link),
        WebLinkAction::System(link.to_string())
    );
    for refused in ["file:///c:/x", "https://u:pw@a.test/", "about:blank"] {
        assert!(
            matches!(state.web_link_action(refused), WebLinkAction::Refused(_)),
            "{refused}"
        );
    }
    state.settings.parsed_config.browser.open_links = LinkTarget::Embedded;
    let open = ClientCommand::BrowserNavigate {
        session_id: "s1".to_string(),
        url: link.into(),
    };
    assert_eq!(
        state.web_link_action(link),
        WebLinkAction::Embedded(open.clone())
    );
    // The URL bar drops what was typed, and Retry after a failure opens the link again.
    state.right_pane_open = true;
    state.right_pane.open_tab(RightPaneTab::Browser);
    state.right_pane.browser.address_type("draft");
    state.prepare_embedded_link(&open);
    assert_eq!(state.right_pane.browser.address_text(), "");
    assert_eq!(state.retry_browser_command(), Some(open));
    state.active_session_id = None;
    assert!(matches!(
        state.web_link_action(link),
        WebLinkAction::Refused(_)
    ));
}

#[test]
fn a_change_of_the_zoom_drops_the_old_picture() {
    let settings = |zoom: u16| ServerEvent::SettingsSnapshot {
        raw_toml: SecretText::from(format!("[browser]\nzoom_percent = {zoom}\n")),
        sha256: zoom.to_string(),
        provider_keys: Vec::new(),
        available_backends: Vec::new(),
        restart_required: Vec::new(),
        problem: None,
        sandbox_support: None,
        setup_status: None,
        has_prior_sessions: false,
        provider_health: Vec::new(),
    };
    let mut state = browsing();
    apply(&mut state, "s1", frame(1, &jpeg(1280, 800)));
    apply(&mut state, "", settings(100));
    assert!(state.right_pane.browser.frame.is_some());
    let _ = state.sync_browser_watch();
    // A click on the old picture would land elsewhere.
    apply(&mut state, "", settings(150));
    assert!(state.right_pane.browser.frame.is_none());
    // The new picture may have come before the settings, so the page is watched anew.
    assert_eq!(
        state.sync_browser_watch(),
        vec![watch("s1", false), watch("s1", true), info()]
    );
    assert!(state.sync_browser_watch().is_empty());
}

#[test]
fn urls_are_completed() {
    for (typed, url) in [
        ("localhost:3000", "http://localhost:3000"),
        (" 127.0.0.1/a ", "http://127.0.0.1/a"),
        ("app.localhost?x=1", "http://app.localhost?x=1"),
        ("[::1]:8080", "http://[::1]:8080"),
        ("example.com", "https://example.com"),
        (
            "localhost.example.com:80",
            "https://localhost.example.com:80",
        ),
        ("127.example.com", "https://127.example.com"),
        ("http://example.com", "http://example.com"),
        ("file:///c:/x", "file:///c:/x"),
        ("about:blank", "about:blank"),
        ("  ", ""),
    ] {
        assert_eq!(complete_url(typed), url, "{typed:?}");
    }
}

#[test]
fn fresh_browser_open_navigates_to_google_once() {
    // App launch and unrelated pane changes never emit BrowserNavigate.
    let mut state = state();
    assert!(state.sync_browser_watch().is_empty());
    assert_eq!(state.fresh_browser_open_command(), None);

    state.right_pane_open = true;
    state.right_pane.open_tab(RightPaneTab::Files);
    assert!(state.sync_browser_watch().is_empty());
    assert_eq!(state.fresh_browser_open_command(), None);

    // Opening a genuinely fresh Browser tab emits Google once.
    state.right_pane.open_tab(RightPaneTab::Browser);
    // The daemon opens the start page, and only if the session has no page.
    assert_eq!(
        state.fresh_browser_open_command(),
        Some(ClientCommand::OpenBrowserTab {
            session_id: "s1".to_string(),
        })
    );
    assert_eq!(DEFAULT_BROWSER_HOME_URL, "https://www.google.com/");

    // Calling again, switching tabs, or reopening the right pane does not re-navigate.
    assert_eq!(state.fresh_browser_open_command(), None);
    state.right_pane.open_tab(RightPaneTab::Files);
    state.right_pane.open_tab(RightPaneTab::Browser);
    assert_eq!(state.fresh_browser_open_command(), None);
    state.toggle_right_pane();
    state.toggle_right_pane();
    assert_eq!(state.fresh_browser_open_command(), None);
}

#[test]
fn fresh_browser_open_preserves_restored_and_agent_pages() {
    // Restored or agent-navigated page with Ready phase and URL.
    let mut state = browsing();
    status(&mut state, false);
    assert_eq!(state.fresh_browser_open_command(), None);

    // Agent already started loading a page before URL arrived.
    let mut loading = browsing();
    apply(
        &mut loading,
        "s1",
        status_event("s1", BrowserPhase::Starting, "", false),
    );
    assert_eq!(loading.fresh_browser_open_command(), None);

    // Even if it closes afterwards, home_navigated prevents overwriting.
    apply(
        &mut loading,
        "s1",
        status_event("s1", BrowserPhase::Closed, "", false),
    );
    assert_eq!(loading.fresh_browser_open_command(), None);

    // User already typed into the address bar before open hook ran.
    let mut typed = browsing();
    typed.right_pane.browser.address_type("example.com");
    assert_eq!(typed.fresh_browser_open_command(), None);

    // No browser installed.
    let mut none = browsing();
    none.right_pane.browser.no_browser = true;
    assert_eq!(none.fresh_browser_open_command(), None);
}

#[test]
fn retry_and_home_commands_use_last_or_default_url() {
    let mut state = browsing();
    // With nothing visited yet, retry falls back to Google home.
    assert_eq!(
        state.retry_browser_command(),
        Some(ClientCommand::BrowserNavigate {
            session_id: "s1".to_string(),
            url: DEFAULT_BROWSER_HOME_URL.into(),
        })
    );

    // Explicit URL navigation updates last_url for retry.
    state.focus_address();
    state.right_pane.browser.address_type("example.com/docs");
    assert_eq!(
        state.navigate_command(),
        Some(ClientCommand::BrowserNavigate {
            session_id: "s1".to_string(),
            url: "https://example.com/docs".into(),
        })
    );
    assert_eq!(
        state.retry_browser_command(),
        Some(ClientCommand::BrowserNavigate {
            session_id: "s1".to_string(),
            url: "https://example.com/docs".into(),
        })
    );

    // Home command resets address bar and overflow menu and navigates to Google.
    state.right_pane.browser.overflow_open = true;
    state.right_pane.browser.address_type("draft");
    assert_eq!(
        state.navigate_home_command(),
        Some(ClientCommand::BrowserNavigate {
            session_id: "s1".to_string(),
            url: DEFAULT_BROWSER_HOME_URL.into(),
        })
    );
    assert!(!state.right_pane.browser.overflow_open);
    assert_eq!(state.right_pane.browser.address_text(), "");
}

#[test]
fn display_state_classifies_loading_blocked_offline_failed_and_empty() {
    let mut view = BrowserView::default();
    assert_eq!(view.display_state(), BrowserDisplayState::Empty);

    view.no_browser = true;
    assert_eq!(view.display_state(), BrowserDisplayState::NoBrowser);
    view.no_browser = false;

    view.apply(&status_event("s1", BrowserPhase::Starting, "", false));
    assert_eq!(view.display_state(), BrowserDisplayState::Loading);

    view.apply(&status_event(
        "s1",
        BrowserPhase::Loading,
        "https://www.google.com/",
        false,
    ));
    assert_eq!(view.display_state(), BrowserDisplayState::Loading);

    view.apply(&status_event(
        "s1",
        BrowserPhase::Ready,
        "https://www.google.com/",
        false,
    ));
    assert_eq!(view.display_state(), BrowserDisplayState::Loading);

    view.apply(&frame(1, &jpeg(1280, 800)));
    assert_eq!(view.display_state(), BrowserDisplayState::Page);

    // Blocked by Zeal policy.
    view.apply(&ServerEvent::BrowserStatus {
        session_id: "s1".to_string(),
        phase: BrowserPhase::Closed,
        url: "https://blocked.test/".into(),
        title: "".into(),
        taken_over: false,
        message: Some("https://blocked.test is not allowed".into()),
        click: None,
    });
    assert_eq!(view.display_state(), BrowserDisplayState::Blocked);

    // Offline / network error (including ERR_CONNECTION_REFUSED).
    for msg in [
        "net::ERR_INTERNET_DISCONNECTED",
        "net::ERR_NAME_NOT_RESOLVED",
        "net::ERR_CONNECTION_REFUSED",
        "browser did not answer in time; request timed out",
    ] {
        view.apply(&ServerEvent::BrowserStatus {
            session_id: "s1".to_string(),
            phase: BrowserPhase::Failed,
            url: "https://example.com/".into(),
            title: "".into(),
            taken_over: false,
            message: Some(msg.into()),
            click: None,
        });
        assert_eq!(view.display_state(), BrowserDisplayState::Offline, "{msg}");
    }

    // Generic failure.
    view.apply(&ServerEvent::BrowserStatus {
        session_id: "s1".to_string(),
        phase: BrowserPhase::Failed,
        url: "https://example.com/".into(),
        title: "".into(),
        taken_over: false,
        message: Some("browser crashed unexpectedly".into()),
        click: None,
    });
    assert_eq!(view.display_state(), BrowserDisplayState::Failed);
}
