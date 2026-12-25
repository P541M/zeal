//! GPUI views composing the 3-Pane Mission Control desktop shell.

mod chat;
mod composer;
mod launchpad;
mod left_pane;
mod palette_modal;
mod right_pane;
mod titlebar;

use crate::GuiLaunchOptions;
use crate::actions::{
    InputFocus, TerminalKeyDecision, apply_palette_action, build_terminal_paste_command,
    commands_for_left_pane_open, commands_for_right_tab, compute_pane_widths,
    compute_terminal_grid, route_terminal_key, sanitize_single_line,
};
use crate::bridge::{BridgeEvent, GuiBridge};
use crate::palette::build_palette_items;
use crate::right_pane::RightPaneTab;
use crate::state::GuiState;
use crate::terminal_model::TerminalModifiers;
use crate::theme::{SurfaceStyle, ThemeMode, ThemeTokens};
use gpui::{
    Context, FocusHandle, IntoElement, KeyDownEvent, ParentElement, Render, Styled, Window, div,
    prelude::*,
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
const TERM_CELL_WIDTH_PX: f32 = 7.4;
const TERM_CELL_HEIGHT_PX: f32 = 16.0;
const TERM_CHROME_HEIGHT_PX: f32 = 128.0;
const TERM_HORIZONTAL_PAD_PX: f32 = 18.0;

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
    last_terminal_size: Option<(u16, u16)>,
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
            last_terminal_size: None,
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
                    // If WorktreeList discovered an active worktree while Diffs tab is open,
                    // fetch its diff automatically.
                    if self.state.right_pane_open
                        && self.state.right_pane.active_tab == RightPaneTab::Diffs
                        && let Some(wt) = self.state.active_worktree_id.clone()
                        && !self.state.right_pane.diffs.awaits(&wt)
                    {
                        self.state
                            .right_pane
                            .diffs
                            .expect_worktree(Some(wt.clone()));
                        let _ = self
                            .bridge
                            .send(ClientCommand::GetWorktreeDiff { worktree_id: wt });
                    }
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

    fn send_commands(&self, commands: Vec<ClientCommand>) {
        for cmd in commands {
            let _ = self.bridge.send(cmd);
        }
    }

    fn current_terminal_grid(&self, window: &Window) -> (u16, u16) {
        let vp = window.viewport_size();
        let (_, right_w) =
            compute_pane_widths(f32::from(vp.width), self.state.left_pane_open, true);
        let pane_w = (right_w - TERM_HORIZONTAL_PAD_PX).max(40.0);
        let pane_h = (f32::from(vp.height) - TERM_CHROME_HEIGHT_PX).max(40.0);
        compute_terminal_grid(pane_w, pane_h, TERM_CELL_WIDTH_PX, TERM_CELL_HEIGHT_PX)
    }

    pub(crate) fn toggle_left_pane(&mut self, cx: &mut Context<Self>) {
        self.state.toggle_left_pane();
        if self.state.left_pane_open {
            self.send_commands(commands_for_left_pane_open(&self.state));
        }
        cx.notify();
    }

    pub(crate) fn toggle_right_pane(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.state.toggle_right_pane();
        if self.state.right_pane_open {
            let (rows, cols) = self.current_terminal_grid(window);
            let tab = self.state.right_pane.active_tab;
            let cmds = commands_for_right_tab(&mut self.state, tab, rows, cols);
            self.send_commands(cmds);
        }
        cx.notify();
    }

    pub(crate) fn select_right_tab(
        &mut self,
        tab: RightPaneTab,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.state.right_pane_open = true;
        self.state.saved_panes_before_focus = None;
        self.state.right_pane.active_tab = tab;
        if tab == RightPaneTab::Terminal {
            self.state.input_focus = InputFocus::Terminal;
        } else if self.state.input_focus == InputFocus::Terminal {
            self.state.input_focus = InputFocus::Composer;
        }
        let (rows, cols) = self.current_terminal_grid(window);
        let cmds = commands_for_right_tab(&mut self.state, tab, rows, cols);
        self.send_commands(cmds);
        cx.notify();
    }

    pub(crate) fn restart_terminal(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(session_id) = self.state.active_session_id.clone() else {
            return;
        };
        let (rows, cols) = self.current_terminal_grid(window);
        self.state.right_pane.open_terminal(&session_id, rows, cols);
        self.last_terminal_size = Some((rows, cols));
        let _ = self.bridge.send(ClientCommand::StartTerminal {
            session_id,
            cols,
            rows,
        });
        self.state.input_focus = InputFocus::Terminal;
        cx.notify();
    }

    pub(crate) fn toggle_focus_mode(&mut self, window: &Window, cx: &mut Context<Self>) {
        let (rows, cols) = self.current_terminal_grid(window);
        let dispatch = apply_palette_action(
            &mut self.state,
            crate::palette::PaletteAction::ToggleFocusMode,
            rows,
            cols,
        );
        self.send_commands(dispatch.commands);
        cx.notify();
    }

    pub(crate) fn toggle_palette(&mut self, cx: &mut Context<Self>) {
        if self.state.palette.is_open() {
            self.close_palette(cx);
            return;
        }
        self.state.search_open = false;
        let files: Vec<String> = self
            .state
            .right_pane
            .files
            .entries
            .iter()
            .filter(|e| !e.is_dir)
            .map(|e| e.path.clone())
            .collect();
        let items = build_palette_items(&self.state.sessions, &files);
        self.state.palette.open(items);
        self.state.input_focus = InputFocus::Palette;
        if self.state.right_pane.files.entries.is_empty()
            && let Some(sid) = self.state.active_session_id.clone()
        {
            self.state.right_pane.files.expect_dir(None);
            let _ = self.bridge.send(ClientCommand::ListWorkspaceFiles {
                session_id: sid,
                path: None,
            });
        }
        cx.notify();
    }

    pub(crate) fn close_palette(&mut self, cx: &mut Context<Self>) {
        self.state.palette.close();
        if self.state.input_focus == InputFocus::Palette {
            self.state.input_focus = InputFocus::Composer;
        }
        cx.notify();
    }

    pub(crate) fn confirm_palette_index(
        &mut self,
        index: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let action = self
            .state
            .palette
            .filtered_items()
            .get(index)
            .map(|item| item.action.clone());
        self.state.palette.close();
        self.state.input_focus = InputFocus::Composer;
        if let Some(action) = action {
            self.dispatch_palette_action(action, window, cx);
        }
        cx.notify();
    }

    fn dispatch_palette_action(
        &mut self,
        action: crate::palette::PaletteAction,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let (rows, cols) = self.current_terminal_grid(window);
        let dispatch = apply_palette_action(&mut self.state, action, rows, cols);
        if dispatch.focus_terminal {
            self.state.input_focus = InputFocus::Terminal;
        }
        self.send_commands(dispatch.commands);
        cx.notify();
    }

    pub(crate) fn confirm_pending_action(&mut self, cx: &mut Context<Self>) {
        if let Some(cmd) = self.state.confirm_pending_action() {
            let _ = self.bridge.send(cmd);
        }
        cx.notify();
    }

    pub(crate) fn submit_side_chat(&mut self, cx: &mut Context<Self>) {
        let content = self.state.side_chat_input.trim().to_string();
        if content.is_empty() {
            return;
        }
        let Some(sid) = self.state.active_session_id.as_deref() else {
            return;
        };
        let cmd = self
            .state
            .right_pane
            .side_chat
            .build_send_command(sid, content, false);
        let _ = self.bridge.send(cmd);
        self.state.side_chat_input.clear();
        cx.notify();
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let key = ks.key.as_str();
        let primary_mod = ks.modifiers.control || ks.modifiers.platform;

        // 1. In-window destructive confirmation modal takes top priority.
        if self.state.pending_confirmation.is_some() {
            if key == "escape" {
                self.state.cancel_confirmation();
                cx.notify();
            } else if key == "enter" {
                self.confirm_pending_action(cx);
            }
            return;
        }

        // 2. Focused terminal captures all keys (including Ctrl+C, Ctrl+K, Tab, Escape)
        //    except the documented F6 leave-terminal shortcut and clipboard paste.
        if self.state.input_focus == InputFocus::Terminal
            && self.state.right_pane_open
            && self.state.right_pane.active_tab == RightPaneTab::Terminal
        {
            if key.eq_ignore_ascii_case("v")
                && ((ks.modifiers.control && ks.modifiers.shift) || ks.modifiers.platform)
            {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                    && let Some(sid) = self.state.active_session_id.as_deref()
                {
                    let bracketed = self
                        .state
                        .active_terminal()
                        .is_some_and(|s| s.bracketed_paste());
                    let _ = self
                        .bridge
                        .send(build_terminal_paste_command(sid, &text, bracketed));
                }
                return;
            }
            if let Some(sid) = self.state.active_session_id.as_deref() {
                let modes = self
                    .state
                    .active_terminal()
                    .map(|s| s.input_modes())
                    .unwrap_or_default();
                let mods = TerminalModifiers {
                    ctrl: ks.modifiers.control,
                    alt: ks.modifiers.alt,
                    shift: ks.modifiers.shift,
                };
                match route_terminal_key(key, mods, ks.key_char.as_deref(), sid, modes) {
                    TerminalKeyDecision::LeaveTerminal => {
                        self.state.input_focus = InputFocus::Composer;
                        cx.notify();
                    }
                    TerminalKeyDecision::Send(cmd) => {
                        let _ = self.bridge.send(cmd);
                    }
                    TerminalKeyDecision::Ignore => {}
                }
            }
            return;
        }

        // 3. Global modifier shortcuts (never capture bare typing keys).
        if primary_mod && !ks.modifiers.alt {
            if key.eq_ignore_ascii_case("k") && !ks.modifiers.shift {
                self.toggle_palette(cx);
                return;
            }
            if key.eq_ignore_ascii_case("f") && ks.modifiers.shift {
                self.toggle_focus_mode(window, cx);
                return;
            }
            if key.eq_ignore_ascii_case("b") && !ks.modifiers.shift {
                self.toggle_left_pane(cx);
                return;
            }
            if key.eq_ignore_ascii_case("j") && !ks.modifiers.shift {
                self.toggle_right_pane(window, cx);
                return;
            }
        }

        // 4. Command Palette modal input.
        if self.state.palette.is_open() {
            if key.eq_ignore_ascii_case("v") && primary_mod {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    let mut q = self.state.palette.query().to_string();
                    q.push_str(&text);
                    self.state.palette.set_query(q);
                    cx.notify();
                }
                return;
            }
            match key {
                "escape" => self.close_palette(cx),
                "down" => {
                    self.state.palette.move_down();
                    cx.notify();
                }
                "up" => {
                    self.state.palette.move_up();
                    cx.notify();
                }
                "enter" => {
                    if let Some(action) = self.state.palette.confirm() {
                        self.state.input_focus = InputFocus::Composer;
                        self.dispatch_palette_action(action, window, cx);
                    }
                }
                "backspace" => {
                    let mut q = self.state.palette.query().to_string();
                    q.pop();
                    self.state.palette.set_query(q);
                    cx.notify();
                }
                "space" if !primary_mod => {
                    let mut q = self.state.palette.query().to_string();
                    q.push(' ');
                    self.state.palette.set_query(q);
                    cx.notify();
                }
                _ => {
                    if let Some(text) = ks.key_char.as_deref()
                        && !primary_mod
                    {
                        let mut q = self.state.palette.query().to_string();
                        q.push_str(text);
                        self.state.palette.set_query(q);
                        cx.notify();
                    }
                }
            }
            return;
        }

        if key == "escape" {
            self.state.search_open = false;
            self.state.mention_suggestions.clear();
            self.state.slash_open = false;
            self.state.input_focus = InputFocus::Composer;
            cx.notify();
            return;
        }

        // Clipboard paste (`Ctrl+V` / `Cmd+V`).
        if key.eq_ignore_ascii_case("v") && primary_mod {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                if self.state.search_open {
                    self.state.search_query.push_str(&text);
                    self.schedule_search_refresh();
                } else if self.state.input_focus == InputFocus::SideChatInput {
                    self.state.side_chat_input.push_str(&text);
                } else {
                    self.state.composer_text.push_str(&text);
                    self.schedule_mention_refresh();
                }
                cx.notify();
            }
            return;
        }

        // Side Chat input focus.
        if self.state.input_focus == InputFocus::SideChatInput
            && self.state.right_pane_open
            && self.state.right_pane.active_tab == RightPaneTab::SideChat
        {
            match key {
                "backspace" => {
                    self.state.side_chat_input.pop();
                    cx.notify();
                }
                "enter" if ks.modifiers.shift => {
                    self.state.side_chat_input.push('\n');
                    cx.notify();
                }
                "enter" => {
                    self.submit_side_chat(cx);
                }
                "space" if !primary_mod => {
                    self.state.side_chat_input.push(' ');
                    cx.notify();
                }
                _ => {
                    if let Some(text) = ks.key_char.as_deref()
                        && !primary_mod
                    {
                        self.state.side_chat_input.push_str(text);
                        cx.notify();
                    }
                }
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = ThemeTokens::for_mode(self.state.theme_mode, self.state.surface_style);
        let vp = window.viewport_size();
        let (left_w, right_w) = compute_pane_widths(
            f32::from(vp.width),
            self.state.left_pane_open,
            self.state.right_pane_open,
        );

        // Resize active PTY terminal only when computed rows/cols actually change.
        if self.state.right_pane_open && self.state.right_pane.active_tab == RightPaneTab::Terminal
        {
            let (rows, cols) = self.current_terminal_grid(window);
            if self.last_terminal_size != Some((rows, cols))
                && let Some(sid) = self.state.active_session_id.clone()
                && self.state.right_pane.terminal_for_session(&sid).is_some()
            {
                self.last_terminal_size = Some((rows, cols));
                if let Some(screen) = self.state.right_pane.terminal_for_session_mut(&sid) {
                    screen.resize(rows, cols);
                }
                let _ = self.bridge.send(ClientCommand::ResizeTerminal {
                    session_id: sid,
                    cols,
                    rows,
                });
            }
        }

        let body = if self.state.is_launchpad() {
            launchpad::render_launchpad(self, &tokens, cx).into_any_element()
        } else {
            chat::render_chat_canvas(self, &tokens, cx).into_any_element()
        };

        div()
            .id("zeal-root")
            .relative()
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
                                .child(format!("Disconnected: {}", sanitize_single_line(&reason))),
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
            .when_some(self.state.status_message.clone(), |el, msg| {
                let is_rejection = msg.starts_with("Rejected:");
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px_3()
                        .py_1()
                        .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                        .border_b_1()
                        .border_color(ThemeTokens::color(if is_rejection {
                            tokens.danger
                        } else {
                            tokens.border_hairline
                        }))
                        .text_xs()
                        .child(
                            div()
                                .text_color(ThemeTokens::color(if is_rejection {
                                    tokens.danger
                                } else {
                                    tokens.text_secondary
                                }))
                                .truncate()
                                .child(sanitize_single_line(&msg)),
                        )
                        .child(
                            div()
                                .id("dismiss-status")
                                .cursor_pointer()
                                .px_1p5()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child("×")
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.state.status_message = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_row()
                    .when(self.state.left_pane_open && left_w > 0.0, |el| {
                        el.child(left_pane::render_left_pane(self, left_w, &tokens, cx))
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
                    .when(self.state.right_pane_open && right_w > 0.0, |el| {
                        el.child(right_pane::render_right_pane(self, right_w, &tokens, cx))
                    }),
            )
            .when(self.state.palette.is_open(), |el| {
                el.child(palette_modal::render_palette_modal(self, &tokens, cx))
            })
            .when_some(
                palette_modal::render_confirmation_modal(self, &tokens, cx),
                |el, modal| el.child(modal),
            )
    }
}
