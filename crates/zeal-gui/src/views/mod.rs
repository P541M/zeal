//! GPUI views composing the Phase 4A desktop shell.

mod chat;
mod composer;
mod launchpad;
mod titlebar;

use crate::GuiLaunchOptions;
use crate::bridge::GuiBridge;
use crate::state::GuiState;
use crate::theme::{SurfaceStyle, ThemeMode, ThemeTokens};
use gpui::{
    Context, FocusHandle, IntoElement, KeyDownEvent, ParentElement, Render, Styled, Window, div,
    prelude::*, px,
};
use std::time::{Duration, Instant};
use zeal_protocol::{
    AutonomyMode, BackendKind, CheckoutMode, ClientCommand, ServerEvent, WorkspaceRef,
};

const POLL_INTERVAL: Duration = Duration::from_millis(16);
const MENTION_DEBOUNCE: Duration = Duration::from_millis(120);

/// Root GPUI view binding [`GuiState`] to [`GuiBridge`].
pub struct ZealGuiApp {
    pub(crate) bridge: GuiBridge,
    pub(crate) state: GuiState,
    pub(crate) focus_handle: FocusHandle,
    launch_backend: Option<BackendKind>,
    launch_model: Option<String>,
    launch_acp_agent: Option<String>,
    launch_mode: Option<AutonomyMode>,
    pending_mention_query: Option<(String, Instant)>,
    pending_search_query: Option<(String, Instant)>,
    _poller: gpui::Task<()>,
}

impl ZealGuiApp {
    /// Initializes the root GPUI view, requests initial session/workspace state,
    /// and starts the foreground event-drain loop.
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

        let _ = bridge.send(ClientCommand::ListSessions);
        let _ = bridge.send(ClientCommand::GetWorkspaceInfo {
            workspace_root: opts.workspace_root.clone(),
        });
        let _ = bridge.send(ClientCommand::GetWorkspaceTrust {
            workspace: WorkspaceRef::Path {
                workspace_root: opts.workspace_root.clone(),
            },
        });

        if let Some(sid) = opts.session_id.clone() {
            state.select_session(sid.clone());
            let _ = bridge.send(ClientCommand::SubscribeSession {
                session_id: sid,
                last_seen_seq: 0,
            });
        } else {
            let _ = bridge.send(ClientCommand::CreateSession {
                workspace_root: opts.workspace_root.clone(),
                title: None,
                backend: opts.backend,
                model: opts.model.clone(),
                autonomy_mode: opts.autonomy_mode,
                acp_agent: opts.acp_agent.clone(),
            });
        }

        let poller = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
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
        });

        Self {
            bridge,
            state,
            focus_handle,
            launch_backend: opts.backend,
            launch_model: opts.model.clone(),
            launch_acp_agent: opts.acp_agent.clone(),
            launch_mode: opts.autonomy_mode,
            pending_mention_query: None,
            pending_search_query: None,
            _poller: poller,
        }
    }

    fn drain_bridge_events(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        while let Some(envelope) = self.bridge.try_recv_event() {
            changed = true;
            if let ServerEvent::SessionCreated { ref session_id, .. } = envelope.event
                && self.state.active_session_id.as_deref() != Some(session_id.as_str())
            {
                let _ = self.bridge.send(ClientCommand::SubscribeSession {
                    session_id: session_id.clone(),
                    last_seen_seq: envelope.seq,
                });
                let _ = self.bridge.send(ClientCommand::GetWorkspaceTrust {
                    workspace: WorkspaceRef::Session {
                        session_id: session_id.clone(),
                    },
                });
            }
            self.state.apply_event(envelope);
        }
        if changed {
            cx.notify();
        }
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
        self.state.search_open = false;
        self.state.composer_text.clear();
        self.state.mention_suggestions.clear();
        self.state.slash_open = false;
        self.state.blocks.clear();
        self.state.pending_approval = None;
        self.state.session_title = "New chat".to_string();
        let _ = self.bridge.send(ClientCommand::CreateSession {
            workspace_root: self.state.workspace_root.clone(),
            title: None,
            backend: self.launch_backend.or(Some(self.state.active_backend)),
            model: self
                .launch_model
                .clone()
                .or_else(|| self.state.model.clone()),
            autonomy_mode: self.launch_mode.or(Some(self.state.autonomy_mode)),
            acp_agent: self
                .launch_acp_agent
                .clone()
                .or_else(|| self.state.acp_agent.clone()),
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
        let _ = self.bridge.send(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: 0,
        });
        let _ = self.bridge.send(ClientCommand::GetWorkspaceTrust {
            workspace: WorkspaceRef::Session { session_id },
        });
    }

    pub(crate) fn submit_composer(&mut self, cx: &mut Context<Self>) {
        let content = self.state.composer_text.trim().to_string();
        if content.is_empty() {
            return;
        }
        let Some(session_id) = self.state.active_session_id.clone() else {
            return;
        };
        if self.state.checkout_mode == CheckoutMode::Worktree {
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

    pub(crate) fn toggle_surface_style(&mut self, cx: &mut Context<Self>) {
        let next = match self.state.surface_style {
            SurfaceStyle::Solid => SurfaceStyle::Frosted,
            SurfaceStyle::Frosted => SurfaceStyle::Solid,
        };
        self.state.set_theme(self.state.theme_mode, next);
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
            _ => {
                if let Some(text) = ks.key_char.as_deref()
                    && !ks.modifiers.control
                    && !ks.modifiers.platform
                {
                    self.state.composer_text.push_str(text);
                    self.schedule_mention_refresh();
                    cx.notify();
                } else if key == "space" && !ks.modifiers.control && !ks.modifiers.platform {
                    self.state.composer_text.push(' ');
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
