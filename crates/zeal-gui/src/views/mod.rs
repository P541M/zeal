//! GPUI views composing the Phase 4A desktop shell.

mod chat;
mod composer;
mod launchpad;
mod titlebar;

use crate::GuiLaunchOptions;
use crate::bridge::{BridgeEvent, GuiBridge};
use crate::state::GuiState;
use crate::theme::{SurfaceStyle, ThemeMode, ThemeTokens};
use gpui::{
    Context, FocusHandle, IntoElement, KeyDownEvent, ParentElement, Render, Styled, Window, div,
    prelude::*, px,
};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use zeal_core::ZealPaths;
use zeal_protocol::{
    AutonomyMode, BackendKind, CheckoutMode, ClientCommand, ServerEvent, WorkspaceRef,
};

const MENTION_DEBOUNCE: Duration = Duration::from_millis(120);
const IDLE_WAKE_TIMEOUT: Duration = Duration::from_secs(2);
const ACTIVE_TICK_TIMEOUT: Duration = Duration::from_millis(50);

/// Root GPUI view binding [`GuiState`] to [`GuiBridge`].
pub struct ZealGuiApp {
    pub(crate) bridge: GuiBridge,
    pub(crate) state: GuiState,
    pub(crate) focus_handle: FocusHandle,
    reconnect_paths: ZealPaths,
    reconnect_exe_path: PathBuf,
    no_daemon: bool,
    launch_backend: Option<BackendKind>,
    launch_model: Option<String>,
    launch_acp_agent: Option<String>,
    launch_mode: Option<AutonomyMode>,
    pending_mention_query: Option<(String, Instant)>,
    pending_search_query: Option<(String, Instant)>,
    initial_list_requested: bool,
    _poller: gpui::Task<()>,
}

impl ZealGuiApp {
    /// Initializes the root GPUI view, requests initial session/workspace state,
    /// and starts the wakeable event-drain loop.
    pub fn new(
        bridge: GuiBridge,
        opts: &GuiLaunchOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut state = GuiState::new(opts.workspace_root.clone());
        state.set_theme(opts.theme_mode, opts.surface_style);
        if let Some(backend) = opts.backend {
            state.active_backend = backend;
        }
        state.model = opts.model.clone();
        state.acp_agent = opts.acp_agent.clone();
        if let Some(mode) = opts.autonomy_mode {
            state.autonomy_mode = mode;
        }

        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);

        let _ = bridge.send(ClientCommand::GetWorkspaceInfo {
            workspace_root: opts.workspace_root.clone(),
        });
        let _ = bridge.send(ClientCommand::GetWorkspaceTrust {
            workspace: WorkspaceRef::Path {
                workspace_root: opts.workspace_root.clone(),
            },
        });

        let initial_list_requested = if let Some(sid) = opts.session_id.clone() {
            state.select_session(sid.clone());
            let _ = bridge.send(ClientCommand::ListSessions);
            let _ = bridge.send(ClientCommand::ResyncSession {
                session_id: sid.clone(),
            });
            let _ = bridge.send(ClientCommand::ListWorktrees { session_id: sid });
            true
        } else {
            state.awaiting_session_create = true;
            let _ = bridge.send(ClientCommand::CreateSession {
                workspace_root: opts.workspace_root.clone(),
                title: None,
                backend: opts.backend,
                model: opts.model.clone(),
                autonomy_mode: opts.autonomy_mode,
                acp_agent: opts.acp_agent.clone(),
            });
            false
        };

        let poller = Self::spawn_event_loop(bridge.wake_handle(), cx);

        Self {
            bridge,
            state,
            focus_handle,
            reconnect_paths: opts.paths.clone(),
            reconnect_exe_path: opts.exe_path.clone(),
            no_daemon: opts.no_daemon,
            launch_backend: opts.backend,
            launch_model: opts.model.clone(),
            launch_acp_agent: opts.acp_agent.clone(),
            launch_mode: opts.autonomy_mode,
            pending_mention_query: None,
            pending_search_query: None,
            initial_list_requested,
            _poller: poller,
        }
    }

    fn spawn_event_loop(
        wake: std::sync::Arc<(std::sync::Mutex<u64>, std::sync::Condvar)>,
        cx: &mut Context<Self>,
    ) -> gpui::Task<()> {
        cx.spawn(async move |this, cx| {
            let mut last_wake = 0u64;
            loop {
                let wait_timeout = this
                    .read_with(cx, |app, _| {
                        if app.pending_mention_query.is_some()
                            || app.pending_search_query.is_some()
                            || app.state.thinking_started_at.is_some()
                        {
                            ACTIVE_TICK_TIMEOUT
                        } else {
                            IDLE_WAKE_TIMEOUT
                        }
                    })
                    .unwrap_or(IDLE_WAKE_TIMEOUT);

                let wake_bg = std::sync::Arc::clone(&wake);
                let next_wake = cx
                    .background_executor()
                    .spawn(async move {
                        if let Ok(guard) = wake_bg.0.lock() {
                            if *guard != last_wake {
                                return *guard;
                            }
                            if let Ok((guard, _)) = wake_bg.1.wait_timeout(guard, wait_timeout) {
                                return *guard;
                            }
                        }
                        last_wake
                    })
                    .await;
                last_wake = next_wake;

                let keep_going = this
                    .update(cx, |app, cx| {
                        app.drain_bridge_events(cx);
                        app.flush_debounced_queries();
                    })
                    .is_ok();
                if !keep_going {
                    break;
                }
            }
        })
    }

    fn drain_bridge_events(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        while let Some(ev) = self.bridge.try_recv_bridge_event() {
            changed = true;
            match ev {
                BridgeEvent::Disconnected(reason) => {
                    self.state.disconnected = Some(reason);
                    self.state.streaming = false;
                    self.state.thinking_started_at = None;
                }
                BridgeEvent::Envelope(envelope) => {
                    if let ServerEvent::SessionCreated { ref session_id, .. } = envelope.event {
                        let will_adopt = self.state.awaiting_session_create
                            || self.state.active_session_id.is_none()
                            || self.state.active_session_id.as_deref() == Some(session_id.as_str());
                        if will_adopt {
                            let _ = self.bridge.send(ClientCommand::SubscribeSession {
                                session_id: session_id.clone(),
                                last_seen_seq: envelope.seq,
                            });
                            let _ = self.bridge.send(ClientCommand::GetWorkspaceTrust {
                                workspace: WorkspaceRef::Session {
                                    session_id: session_id.clone(),
                                },
                            });
                            if !self.initial_list_requested {
                                self.initial_list_requested = true;
                                let _ = self.bridge.send(ClientCommand::ListSessions);
                            }
                        }
                    }
                    self.state.apply_event(envelope);
                }
            }
        }
        if changed || self.state.thinking_started_at.is_some() {
            cx.notify();
        }
    }

    pub(crate) fn reconnect_daemon(&mut self, cx: &mut Context<Self>) {
        if self.no_daemon {
            return;
        }
        match GuiBridge::connect_daemon(
            self.reconnect_paths.clone(),
            self.reconnect_exe_path.clone(),
        ) {
            Ok(new_bridge) => {
                let wake = new_bridge.wake_handle();
                self.bridge = new_bridge;
                self.state.disconnected = None;
                self.state.status_message = Some("Reconnected to daemon".to_string());
                self._poller = Self::spawn_event_loop(wake, cx);
                let _ = self.bridge.send(ClientCommand::ListSessions);
                let _ = self.bridge.send(ClientCommand::GetWorkspaceInfo {
                    workspace_root: self.state.workspace_root.clone(),
                });
                if let Some(sid) = self.state.active_session_id.clone() {
                    self.request_session_sync(sid);
                }
            }
            Err(err) => {
                self.state.disconnected = Some(err.to_string());
            }
        }
        cx.notify();
    }

    fn flush_debounced_queries(&mut self) {
        let now = Instant::now();
        if let Some((query, due)) = self.pending_mention_query.clone()
            && now >= due
        {
            self.pending_mention_query = None;
            if let Some(session_id) = self.state.active_session_id.clone() {
                self.state.mention_query_in_flight = Some(query.clone());
                let _ = self.bridge.send(ClientCommand::ResolveMentionQuery {
                    session_id,
                    query,
                    limit: 12,
                });
            }
        }
        if let Some((query, due)) = self.pending_search_query.clone()
            && now >= due
        {
            self.pending_search_query = None;
            let _ = self
                .bridge
                .send(ClientCommand::SearchSessions { query, limit: 15 });
        }
    }

    pub(crate) fn schedule_mention_refresh(&mut self) {
        if let Some(prefix) = self.state.active_mention_prefix() {
            let owned = prefix.to_string();
            self.pending_mention_query = Some((owned, Instant::now() + MENTION_DEBOUNCE));
        } else {
            self.pending_mention_query = None;
            self.state.mention_suggestions.clear();
            self.state.mention_selected = 0;
            self.state.mention_query_in_flight = None;
        }
        self.state.slash_open =
            self.state.composer_text.starts_with('/') && !self.state.composer_text.contains(' ');
    }

    pub(crate) fn schedule_search_refresh(&mut self) {
        self.pending_search_query = Some((
            self.state.search_query.clone(),
            Instant::now() + MENTION_DEBOUNCE,
        ));
    }

    pub(crate) fn create_new_session(&mut self, cx: &mut Context<Self>) {
        // Prefer the user's current active session settings, falling back to CLI launch flags.
        let backend = Some(self.state.active_backend).or(self.launch_backend);
        let model = self
            .state
            .model
            .clone()
            .or_else(|| self.launch_model.clone());
        let autonomy_mode = Some(self.state.autonomy_mode).or(self.launch_mode);
        let acp_agent = self
            .state
            .acp_agent
            .clone()
            .or_else(|| self.launch_acp_agent.clone());

        self.state.begin_new_session();
        self.initial_list_requested = false;
        let _ = self.bridge.send(ClientCommand::CreateSession {
            workspace_root: self.state.workspace_root.clone(),
            title: None,
            backend,
            model,
            autonomy_mode,
            acp_agent,
        });
        cx.notify();
    }

    pub(crate) fn switch_to_session(&mut self, session_id: String, cx: &mut Context<Self>) {
        self.state.search_open = false;
        self.state.select_session(session_id.clone());
        self.request_session_sync(session_id);
        cx.notify();
    }

    pub(crate) fn navigate_back(&mut self, cx: &mut Context<Self>) {
        if let Some(sid) = self.state.navigate_back() {
            self.request_session_sync(sid);
            cx.notify();
        }
    }

    pub(crate) fn navigate_forward(&mut self, cx: &mut Context<Self>) {
        if let Some(sid) = self.state.navigate_forward() {
            self.request_session_sync(sid);
            cx.notify();
        }
    }

    fn request_session_sync(&self, session_id: String) {
        // Use `ResyncSession` (from_start = true) so returning to a previously
        // visited session on the same connection replays full history (C1).
        let _ = self.bridge.send(ClientCommand::ResyncSession {
            session_id: session_id.clone(),
        });
        let _ = self.bridge.send(ClientCommand::GetWorkspaceTrust {
            workspace: WorkspaceRef::Session {
                session_id: session_id.clone(),
            },
        });
        let _ = self.bridge.send(ClientCommand::GetWorkspaceInfo {
            workspace_root: self.state.workspace_root.clone(),
        });
        let _ = self
            .bridge
            .send(ClientCommand::ListWorktrees { session_id });
    }

    pub(crate) fn cycle_autonomy_mode(&mut self, cx: &mut Context<Self>) {
        let next = match self.state.autonomy_mode {
            AutonomyMode::Plan => AutonomyMode::Supervised,
            AutonomyMode::Supervised => AutonomyMode::AutoWorkspace,
            AutonomyMode::AutoWorkspace | AutonomyMode::Yolo => AutonomyMode::Plan,
        };
        if let Some(session_id) = self.state.active_session_id.clone() {
            let _ = self.bridge.send(ClientCommand::SetAutonomyMode {
                session_id,
                mode: next,
            });
        } else {
            self.state.autonomy_mode = next;
        }
        cx.notify();
    }

    fn handle_slash_command(&mut self, content: &str, session_id: &str) -> bool {
        let mut parts = content.split_whitespace();
        let Some(cmd) = parts.next() else {
            return false;
        };
        match cmd {
            "/compact" => {
                let _ = self.bridge.send(ClientCommand::CompactSession {
                    session_id: session_id.to_string(),
                });
                true
            }
            "/rewind" => {
                let _ = self.bridge.send(ClientCommand::ListCheckpoints {
                    session_id: session_id.to_string(),
                });
                true
            }
            "/worktree" => {
                self.state.set_checkout_mode(CheckoutMode::Worktree);
                if self.state.active_worktree_id.is_none() && !self.state.worktree_pending {
                    self.state.worktree_pending = true;
                    let _ = self.bridge.send(ClientCommand::CreateWorktree {
                        session_id: session_id.to_string(),
                        label: None,
                    });
                } else {
                    self.state.status_message = Some("Worktree mode already active".to_string());
                }
                true
            }
            "/mode" => {
                let target = match parts.next() {
                    Some("plan") => Some(AutonomyMode::Plan),
                    Some("supervised") => Some(AutonomyMode::Supervised),
                    Some("auto") | Some("auto-workspace") => Some(AutonomyMode::AutoWorkspace),
                    _ => None,
                };
                if let Some(mode) = target {
                    let _ = self.bridge.send(ClientCommand::SetAutonomyMode {
                        session_id: session_id.to_string(),
                        mode,
                    });
                } else {
                    self.state.status_message =
                        Some("Usage: /mode <plan|supervised|auto>".to_string());
                }
                true
            }
            _ => false,
        }
    }

    pub(crate) fn submit_composer(&mut self, cx: &mut Context<Self>) {
        let content = self.state.composer_text.trim().to_string();
        if content.is_empty() {
            return;
        }
        let Some(session_id) = self.state.active_session_id.clone() else {
            return;
        };
        if content.starts_with('/') && self.handle_slash_command(&content, &session_id) {
            self.state.composer_text.clear();
            self.state.mention_suggestions.clear();
            self.state.mention_selected = 0;
            self.state.slash_open = false;
            cx.notify();
            return;
        }
        if self.state.checkout_mode == CheckoutMode::Worktree
            && self.state.active_worktree_id.is_none()
            && !self.state.worktree_pending
        {
            self.state.worktree_pending = true;
            let _ = self.bridge.send(ClientCommand::CreateWorktree {
                session_id: session_id.clone(),
                label: None,
            });
        }
        let _ = self.bridge.send(ClientCommand::SendPrompt {
            session_id,
            content,
        });
        self.state.composer_text.clear();
        self.state.mention_suggestions.clear();
        self.state.mention_selected = 0;
        self.state.slash_open = false;
        cx.notify();
    }

    pub(crate) fn toggle_theme_mode(&mut self, cx: &mut Context<Self>) {
        let next = match self.state.theme_mode {
            ThemeMode::Light => ThemeMode::Dark,
            ThemeMode::Dark => ThemeMode::Light,
        };
        self.state.set_theme(next, self.state.surface_style);
        cx.notify();
    }

    pub(crate) fn toggle_surface_style(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = match self.state.surface_style {
            SurfaceStyle::Solid => SurfaceStyle::Frosted,
            SurfaceStyle::Frosted => SurfaceStyle::Solid,
        };
        self.state.set_theme(self.state.theme_mode, next);
        window.set_background_appearance(ThemeTokens::window_background(next));
        cx.notify();
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let key = ks.key.as_str();

        if key == "escape" {
            self.state.search_open = false;
            self.state.mention_suggestions.clear();
            self.state.slash_open = false;
            cx.notify();
            return;
        }

        // Clipboard paste (`Ctrl+V` / `Cmd+V`).
        if key.eq_ignore_ascii_case("v") && (ks.modifiers.control || ks.modifiers.platform) {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                if self.state.search_open {
                    self.state.search_query.push_str(&text);
                    self.schedule_search_refresh();
                } else {
                    self.state.composer_text.push_str(&text);
                    self.schedule_mention_refresh();
                }
                cx.notify();
            }
            return;
        }

        if self.state.search_open {
            match key {
                "backspace" => {
                    self.state.search_query.pop();
                    self.schedule_search_refresh();
                    cx.notify();
                }
                "down" => {
                    if !self.state.search_results.is_empty() {
                        self.state.search_selected = (self.state.search_selected + 1)
                            .min(self.state.search_results.len() - 1);
                        cx.notify();
                    }
                }
                "up" => {
                    self.state.search_selected = self.state.search_selected.saturating_sub(1);
                    cx.notify();
                }
                "enter" => {
                    if let Some(item) = self.state.search_results.get(self.state.search_selected) {
                        let sid = item.session_id.clone();
                        self.switch_to_session(sid, cx);
                    }
                }
                "space" if !ks.modifiers.control && !ks.modifiers.platform => {
                    self.state.search_query.push(' ');
                    self.schedule_search_refresh();
                    cx.notify();
                }
                _ => {
                    if let Some(text) = ks.key_char.as_deref()
                        && !ks.modifiers.control
                        && !ks.modifiers.platform
                    {
                        self.state.search_query.push_str(text);
                        self.schedule_search_refresh();
                        cx.notify();
                    }
                }
            }
            return;
        }

        // Composer keyboard handling.
        if !self.state.mention_suggestions.is_empty() {
            match key {
                "down" => {
                    self.state.mention_selected = (self.state.mention_selected + 1)
                        .min(self.state.mention_suggestions.len() - 1);
                    cx.notify();
                    return;
                }
                "up" => {
                    self.state.mention_selected = self.state.mention_selected.saturating_sub(1);
                    cx.notify();
                    return;
                }
                "tab" | "enter" => {
                    if let Some(item) = self
                        .state
                        .mention_suggestions
                        .get(self.state.mention_selected)
                        .cloned()
                    {
                        self.state.accept_mention(&item.insert_text);
                        cx.notify();
                        return;
                    }
                }
                _ => {}
            }
        }

        match key {
            "backspace" => {
                self.state.composer_text.pop();
                self.schedule_mention_refresh();
                cx.notify();
            }
            "enter" if ks.modifiers.shift => {
                self.state.composer_text.push('\n');
                self.schedule_mention_refresh();
                cx.notify();
            }
            "enter" => {
                self.submit_composer(cx);
            }
            "space" if !ks.modifiers.control && !ks.modifiers.platform => {
                self.state.composer_text.push(' ');
                self.schedule_mention_refresh();
                cx.notify();
            }
            _ => {
                if let Some(text) = ks.key_char.as_deref()
                    && !ks.modifiers.control
                    && !ks.modifiers.platform
                {
                    self.state.composer_text.push_str(text);
                    self.schedule_mention_refresh();
                    cx.notify();
                }
            }
        }
    }
}

impl Render for ZealGuiApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = ThemeTokens::for_mode(self.state.theme_mode, self.state.surface_style);

        let body = if self.state.is_launchpad() {
            launchpad::render_launchpad(self, &tokens, cx).into_any_element()
        } else {
            chat::render_chat_canvas(self, &tokens, cx).into_any_element()
        };

        div()
            .id("zeal-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .flex()
            .flex_col()
            .size_full()
            .bg(ThemeTokens::color(tokens.bg_canvas))
            .text_color(ThemeTokens::color(tokens.text_primary))
            .child(titlebar::render_titlebar(self, &tokens, cx))
            .when_some(self.state.disconnected.clone(), |el, reason| {
                let can_reconnect = !self.no_daemon;
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px_3()
                        .py_1p5()
                        .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                        .border_b_1()
                        .border_color(ThemeTokens::color(tokens.danger))
                        .text_xs()
                        .child(
                            div()
                                .text_color(ThemeTokens::color(tokens.danger))
                                .child(format!("Disconnected: {reason}")),
                        )
                        .when(can_reconnect, |row| {
                            row.child(
                                div()
                                    .id("reconnect-btn")
                                    .cursor_pointer()
                                    .px_2p5()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(ThemeTokens::color(tokens.accent))
                                    .text_color(ThemeTokens::color(tokens.bg_canvas))
                                    .child("Reconnect")
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.reconnect_daemon(cx);
                                    })),
                            )
                        }),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_row()
                    .when(self.state.left_pane_open, |el| {
                        el.child(
                            div()
                                .w(px(220.0))
                                .h_full()
                                .border_r_1()
                                .border_color(ThemeTokens::color(tokens.border_hairline))
                                .bg(ThemeTokens::color(tokens.bg_surface))
                                .p_3()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child("Threads pane (Phase 4B)"),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .child(body),
                    )
                    .when(self.state.right_pane_open, |el| {
                        el.child(
                            div()
                                .w(px(260.0))
                                .h_full()
                                .border_l_1()
                                .border_color(ThemeTokens::color(tokens.border_hairline))
                                .bg(ThemeTokens::color(tokens.bg_surface))
                                .p_3()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child("Inspector pane (Phase 4B)"),
                        )
                    }),
            )
    }
}
