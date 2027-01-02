//! GPUI views composing the 3-Pane Mission Control desktop shell.

mod activity;
mod branch_picker;
mod browser;
mod chat;
mod composer;
mod connections;
mod launchpad;
mod left_pane;
mod onboarding;
mod palette_modal;
mod permission_modal;
mod profile;
mod provider_login;
mod pull_review;
mod right_pane;
mod settings;
mod titlebar;

use crate::GuiLaunchOptions;
use crate::actions::{
    InputFocus, KeyTarget, LEAVE_TERMINAL_KEY, PendingConfirmation, TerminalKeyDecision,
    apply_palette_action, build_terminal_paste_command, clamp_dragged_left_width,
    clamp_dragged_right_width, commands_for_left_pane_open, commands_for_right_tab,
    commands_for_session, compute_pane_widths_with_overrides, compute_terminal_grid,
    route_terminal_key, sanitize_single_line,
};
use crate::anim::{
    CARET_BLINK_INTERVAL, CONTEXT_RING_DURATION, PANE_SLIDE_DURATION, POPUP_ENTER_DURATION,
    REASONING_THUMB_DURATION, SETTINGS_EXIT_DURATION, SmoothValue, THERMAL_SHIMMER_PERIOD_SECS,
    caret_is_visible, nearest_stop_index, slider_fraction_from_x, stop_fraction,
};
use crate::bridge::{BridgeEvent, GuiBridge};
use crate::connections::{HubConfirmation, HubFocus, HubOrigin};
use crate::icons::{Icon, lucide_icon};
use crate::models::{
    ModelSpec, ProviderBrand, ProviderGroup, ReasoningLevel, filter_provider_groups,
};
use crate::palette::{PaletteAction, build_palette_items};
use crate::provider_login::{FocusKey, focus_key};
use crate::right_pane::RightPaneTab;
use crate::settings_model::{OriginList, SettingsFocus, SettingsSection};
use crate::shortcuts::{Movement, ShortcutAction, scrolled};
use crate::state::{
    ActivityAction, GuiState, NewProjectField, NewProjectMode, SetupAgentMode, SetupFocus,
    SetupStep, WebLinkAction, format_prompt_with_attachments,
};
use crate::terminal_model::TerminalModifiers;
use crate::text_cursor::{
    CursorStep, TextCursor, backspace_at_selection, clamp_char_boundary, delete_at_selection,
    insert_at_selection, move_selection, selected_range,
};
use crate::theme::{SurfaceStyle, ThemeMode, ThemeTokens, parse_hex_rgb, radius};
use crate::transcript_rows::TranscriptRows;
use gpui::{
    Bounds, BoxShadow, ClipboardItem, Context, CursorStyle, FocusHandle, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement, PathPromptOptions, Pixels, Point,
    Render, ScrollHandle, Size, Styled, TextLayout, Window, WindowAppearance, div, font, point,
    prelude::*, px, rgba,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};
use zeal_core::ZealPaths;
use zeal_protocol::{
    AutonomyMode, BackendKind, CheckoutMode, ClientCommand, ConnectionKey, ConnectionMutation,
    EventEnvelope, MemoryChange, ServerEvent, SetupStatus, WorkspaceRef, WorktreeStatus,
};

const MENTION_DEBOUNCE: Duration = Duration::from_millis(120);
const IDLE_WAKE_TIMEOUT: Duration = Duration::from_secs(2);
const ACTIVE_TICK_TIMEOUT: Duration = Duration::from_millis(50);
const REDUCED_MOTION_TICK_TIMEOUT: Duration = Duration::from_secs(1);
/// Longest time that events are processed at once, so that the window keeps up with input.
const DRAIN_BUDGET: Duration = Duration::from_millis(8);
/// Time for input and painting between two rounds of a long backlog.
const DRAIN_PAUSE: Duration = Duration::from_millis(4);
/// Terminal output that is processed between two looks at the clock.
const TERMINAL_SLICE_BYTES: usize = 2048;
pub(crate) const TERM_PADDING_PX: f32 = 12.0;
/// Files that the palette shows for a query.
const PALETTE_FILE_LIMIT: u32 = 50;
const DEFAULT_TERMINAL_GRID: (u16, u16) = (24, 80);

#[cfg(target_os = "windows")]
pub(crate) const MONO_FONT: &str = "Consolas";
#[cfg(target_os = "macos")]
pub(crate) const MONO_FONT: &str = "Menlo";
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub(crate) const MONO_FONT: &str = "DejaVu Sans Mono";

/// Current UI font family synchronized from `GuiAppearance::ui_font_family()`
/// so separate GPUI tooltip views follow font preference changes live.
struct ActiveTooltipFont(Option<&'static str>);

impl gpui::Global for ActiveTooltipFont {}

pub(crate) const TOOLTIP_FONT_SIZE_PX: f32 = crate::theme::font_size::BUTTON;
pub(crate) const TOOLTIP_LINE_HEIGHT_PX: f32 = 17.5;
pub(crate) const TOOLTIP_MAX_WIDTH_PX: f32 = 360.0;

pub(crate) const SINGLE_LINE_FIELD_HEIGHT_PX: f32 = 34.0;
pub(crate) const SINGLE_LINE_FIELD_INSET_X_PX: f32 = 12.0;
pub(crate) const SINGLE_LINE_FIELD_LINE_HEIGHT_PX: f32 = 18.0;
pub(crate) const SINGLE_LINE_FIELD_CARET_HEIGHT_PX: f32 = 16.0;

/// Small GPUI view rendered inside hover tooltips across the Zeal UI.
struct HoverTextTooltip {
    text: String,
    bg: u32,
    border: u32,
    fg: u32,
}

impl Render for HoverTextTooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ui_font_family = cx.try_global::<ActiveTooltipFont>().and_then(|g| g.0);
        div()
            .when_some(ui_font_family, |el, family| el.font_family(family))
            .max_w(px(TOOLTIP_MAX_WIDTH_PX))
            .px(px(10.0))
            .py(px(5.0))
            .rounded_lg()
            .border_1()
            .border_color(ThemeTokens::color(self.border))
            .bg(ThemeTokens::color(self.bg))
            .shadow_md()
            .overflow_hidden()
            .whitespace_normal()
            .text_size(px(TOOLTIP_FONT_SIZE_PX))
            .line_height(px(TOOLTIP_LINE_HEIGHT_PX))
            .font_weight(gpui::FontWeight::NORMAL)
            .text_color(ThemeTokens::color(self.fg))
            .child(self.text.clone())
    }
}

/// Builds a GPUI hover tooltip builder matching Zeal's popover theme tokens.
pub(crate) fn text_tooltip(
    text: impl Into<String>,
    tokens: &ThemeTokens,
) -> impl Fn(&mut Window, &mut gpui::App) -> gpui::AnyView + 'static {
    let text = text.into();
    let bg = tokens.popover_bg();
    let border = tokens.border_subtle;
    let fg = tokens.text_primary;
    move |_w, cx| {
        let text = text.clone();
        cx.new(|_| HoverTextTooltip {
            text,
            bg,
            border,
            fg,
        })
        .into()
    }
}

/// Display content for [`single_line_field`], sharing one baseline across
/// placeholder, unfocused text and focused caret windows.
pub(crate) enum SingleLineContent {
    Placeholder(String),
    Text(String),
    FocusedWindow { before: String, after: String },
}

/// Shared single-line text field chrome used by Add Project and browser origin/URL inputs.
/// Always reserves a 1px border so focus changes never shift text or placeholder baselines.
pub(crate) fn single_line_field(
    id: impl Into<gpui::ElementId>,
    content: SingleLineContent,
    focused: bool,
    invalid: bool,
    caret_visible: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    let is_placeholder = matches!(content, SingleLineContent::Placeholder(_));
    let border_color = if invalid {
        tokens.danger
    } else if focused {
        tokens.border_focus
    } else {
        tokens.border_subtle
    };
    let text_color = if is_placeholder {
        tokens.text_muted
    } else {
        tokens.text_primary
    };

    div()
        .id(id)
        .cursor_text()
        .w_full()
        .min_w_0()
        .h(px(SINGLE_LINE_FIELD_HEIGHT_PX))
        .px(px(SINGLE_LINE_FIELD_INSET_X_PX))
        .rounded(px(radius::CONTROL))
        .border_1()
        .border_color(ThemeTokens::color(border_color))
        .bg(ThemeTokens::color(tokens.surface_input_subtle))
        .flex()
        .items_center()
        .overflow_hidden()
        .text_size(px(crate::theme::font_size::BASE))
        .line_height(px(SINGLE_LINE_FIELD_LINE_HEIGHT_PX))
        .text_color(ThemeTokens::color(text_color))
        .child(match content {
            SingleLineContent::Placeholder(placeholder) => div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .when(focused, |row| {
                    row.child(caret_bar(
                        caret_visible,
                        SINGLE_LINE_FIELD_CARET_HEIGHT_PX,
                        tokens,
                    ))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .truncate()
                        .child(placeholder),
                )
                .into_any_element(),
            SingleLineContent::Text(display) => div()
                .flex_1()
                .min_w_0()
                .whitespace_nowrap()
                .truncate()
                .child(display)
                .into_any_element(),
            SingleLineContent::FocusedWindow { before, after } => div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .whitespace_nowrap()
                .when(!before.is_empty(), |el| el.child(before))
                .child(caret_bar(
                    caret_visible,
                    SINGLE_LINE_FIELD_CARET_HEIGHT_PX,
                    tokens,
                ))
                .when(!after.is_empty(), |el| el.child(after))
                .into_any_element(),
        })
}

/// Renders a crisp, blinking neutral vertical text caret with zero
/// layout width so focusing or blurring an input never shifts placeholder text.
pub(crate) fn caret_bar(visible: bool, height_px: f32, tokens: &ThemeTokens) -> impl IntoElement {
    div()
        .relative()
        .w(px(0.0))
        .h(px(height_px))
        .flex_shrink_0()
        .flex()
        .items_center()
        .child(
            div()
                .absolute()
                .left(px(-1.0))
                .top(px(1.0))
                .w(px(1.5))
                .h(px(height_px))
                .rounded_full()
                .bg(ThemeTokens::color(tokens.text_primary))
                .opacity(if visible { 1.0 } else { 0.0 }),
        )
}

#[derive(Debug, Clone)]
pub(crate) struct ProjectDragState {
    pub workspace_root: String,
    pub display_name: String,
    pub start_y: f32,
    pub current_y: f32,
    pub active: bool,
    pub was_collapsed: bool,
    pub target_index: usize,
    pub project_order: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaneResizeSide {
    Left,
    Right,
    RightSplit,
    FileExplorer,
}

type ReviewScrollSlot = (
    gpui::UniformListScrollHandle,
    Option<std::sync::Arc<crate::right_pane::ReviewRows>>,
);

/// Root GPUI view binding [`GuiState`] to [`GuiBridge`].
pub struct ZealGuiApp {
    pub(crate) bridge: GuiBridge,
    window_focused: bool,
    pub(crate) state: GuiState,
    pub(crate) focus_handle: FocusHandle,
    /// The chat link under the pointer and where the pointer is.
    pub(crate) hovered_link: Option<(chat::LinkRef, gpui::Point<Pixels>)>,
    /// The chat link whose destination a right-click pinned open.
    pub(crate) pinned_link: Option<chat::LinkRef>,
    /// Code block whose button says "Copied".
    copied_code: Option<chat::LinkRef>,
    /// The Cancel button of the sign-out confirmation, focused when it opens.
    pub(crate) sign_out_cancel_focus: FocusHandle,
    /// Keyboard focus handle for the composer context-window ring trigger.
    pub(crate) context_ring_focus: FocusHandle,
    /// Single tab-stop focus handle for keyboard navigation across the virtualized Review list.
    pub(crate) review_list_focus: FocusHandle,
    /// Enter or Space went down on a focused button. Its release clicks that button, which
    /// must not happen for a release that follows Enter on a confirmation dialog.
    pub(crate) button_key_down: bool,
    reconnect_paths: ZealPaths,
    reconnect_exe_path: PathBuf,
    no_daemon: bool,
    launch_backend: Option<BackendKind>,
    launch_model: Option<String>,
    launch_acp_agent: Option<String>,
    launch_mode: Option<AutonomyMode>,
    pending_mention_query: Option<(Option<String>, String, Instant)>,
    pending_search_query: Option<(String, Instant)>,
    initial_list_requested: bool,
    pending_file_query: Option<(String, Instant)>,
    /// Space for the terminal, once it was laid out.
    terminal_areas: HashMap<u64, Size<Pixels>>,
    /// Scroll position of the right pane's tab strip.
    pub(crate) tab_strip_scroll: gpui::ScrollHandle,
    /// Active tab and strip width that the strip was last scrolled for, and whether it was
    /// scrolled again with the strip's new bounds.
    pub(crate) tab_strip_revealed: Option<(u64, u32, bool)>,
    /// Width of one column of code.
    pub(crate) code_cell_width: f32,
    /// Scroll position of the text editor in Settings.
    pub(crate) editor_scroll: ScrollHandle,
    pub(crate) chat_scroll: ScrollHandle,
    pub(crate) transcript_rows: Rc<RefCell<TranscriptRows>>,
    pub(crate) palette_scroll: gpui::UniformListScrollHandle,
    settings_scroll: HashMap<Option<SettingsSection>, ScrollHandle>,
    settings_nav: ScrollHandle,
    settings_jump: Option<&'static str>,
    settings_target: Option<(&'static str, gpui::ScrollAnchor)>,
    settings_nav_position: Option<(SettingsSection, usize, bool)>,
    pub(crate) permission_scroll: ScrollHandle,
    last_applied_surface: SurfaceStyle,
    last_applied_theme_mode: ThemeMode,
    last_applied_window_opacity: u8,
    last_applied_rem_size: f32,
    settings_menu: Option<&'static str>,
    provider_account_menu: Option<(zeal_core::ProviderId, usize)>,
    /// Side chat tab whose inline model picker popover is open, if any.
    pub(crate) side_model_menu_tab: Option<u64>,
    pub(crate) model_picker_selected: usize,
    pub(crate) model_picker_origin: ModelPickerOrigin,
    pub(crate) model_picker_notice: Option<String>,
    pub(crate) model_list_scroll: ScrollHandle,
    pub(crate) branch_menu_scroll: ScrollHandle,
    pub(crate) branch_picker_scroll: ScrollHandle,
    /// Scroll handles and last rendered virtualized row sets for Review tabs,
    /// keyed by `(tab_id, ReviewListMode)`.
    file_scrolls: HashMap<u64, gpui::UniformListScrollHandle>,
    pub(crate) review_list_scrolls:
        HashMap<(u64, crate::right_pane::ReviewListMode), ReviewScrollSlot>,
    pub(crate) opacity_dragging: bool,
    pub(crate) opacity_slider_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    pub(crate) project_expand_anims: HashMap<String, SmoothValue>,
    pub(crate) project_expand_values: HashMap<String, f32>,
    pub(crate) archived_expand_anim: SmoothValue,
    pub(crate) archived_expand_value: f32,
    pub(crate) archived_scroll: ScrollHandle,
    pub(crate) project_drag: Option<ProjectDragState>,
    pub(crate) project_header_bounds: Rc<RefCell<Vec<crate::right_pane::ProjectHeaderBounds>>>,
    pub(crate) left_threads_scroll_bounds: Rc<RefCell<Option<crate::right_pane::SidebarBounds>>>,
    left_pane_anim: SmoothValue,
    right_pane_anim: SmoothValue,
    activity_anim: SmoothValue,
    tool_chooser_anim: SmoothValue,
    settings_fade: SmoothValue,
    pending_settings_focus_restore: bool,
    closing_settings: Option<ClosingSettingsSnapshot>,
    pub(crate) right_pane_trigger_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    pub(crate) right_pane_plus_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    last_tool_chooser_layout: Option<(crate::right_pane::ToolChooserLayout, bool)>,
    intro: onboarding::Intro,
    setup_failed: bool,
    checking_providers: bool,
    setup_check_started: Instant,
    onboarding_anim: SmoothValue,
    onboarding_progress_val: f32,
    pub(crate) main_composer_dock_progress: f32,
    side_composer_dock_progress: HashMap<u64, f32>,
    context_gauge_anim: SmoothValue,
    pub(crate) context_ring_fill: f32,
    reasoning_thumb_anim: SmoothValue,
    pub(crate) reasoning_thumb_fraction: f32,
    pub(crate) reasoning_dragging: bool,
    pub(crate) reasoning_drag_fraction: Option<f32>,
    pub(crate) reasoning_drag_preview_level: Option<ReasoningLevel>,
    pub(crate) reasoning_hover_stop: Option<usize>,
    pub(crate) reasoning_wave_phase: f32,
    reasoning_wave_epoch: Instant,
    pub(crate) model_selected_provider: Option<ProviderBrand>,
    pub(crate) reasoning_slider_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    pub(crate) model_trigger_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    pub(crate) side_model_trigger_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    pub(crate) last_viewport_height: f32,
    left_pane_width_override: Option<f32>,
    right_pane_width_override: Option<f32>,
    pub(crate) file_explorer_width_override: Option<f32>,
    pub(crate) resizing_pane: Option<PaneResizeSide>,
    pub(crate) last_caret_activity: Instant,
    pub(crate) caret_visible: bool,
    pub(crate) composer_layout: Rc<RefCell<Option<TextLayout>>>,
    pub(crate) composer_scroll: ScrollHandle,
    pub(crate) composer_chips_scroll: ScrollHandle,
    pub(crate) composer_last_viewport: Rc<RefCell<Option<composer::ComposerViewportSnapshot>>>,
    pub(crate) composer_reveal_caret: bool,
    pub(crate) composer_selecting: bool,
    browser_surface: browser::BrowserSurface,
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
        let mut state = match opts.workspace_root.clone() {
            Some(ws) => GuiState::new(ws),
            None if opts.session_id.is_some() => {
                let mut s = GuiState::new_without_workspace();
                s.awaiting_initial_workspace = false;
                s
            }
            None => GuiState::new_without_workspace(),
        };
        state.state_dir = Some(opts.paths.state_dir.clone());
        state.build = opts.build.clone();
        state.settings.parsed_config.privacy.mode = opts.privacy_mode;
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
        let sign_out_cancel_focus = cx.focus_handle().tab_index(0).tab_stop(true);
        let context_ring_focus = cx.focus_handle().tab_index(0).tab_stop(true);
        let review_list_focus = cx.focus_handle().tab_index(0).tab_stop(true);
        cx.on_blur(&review_list_focus, window, |app, _window, cx| {
            let mut cleared = false;
            for diffs in app.state.right_pane.iter_diffs_mut() {
                cleared |= diffs.focused_row.take().is_some();
            }
            if cleared {
                cx.notify();
            }
        })
        .detach();
        cx.on_focus(&context_ring_focus, window, |app, _window, cx| {
            if app.state.set_context_ring_focused(true) {
                cx.notify();
            }
        })
        .detach();
        cx.on_blur(&context_ring_focus, window, |app, _window, cx| {
            if app.state.set_context_ring_focused(false) {
                cx.notify();
            }
        })
        .detach();
        // A focused button can disappear with its panel. Keys must still arrive.
        cx.on_focus_lost(window, |app, window, _cx| app.focus_handle.focus(window))
            .detach();

        state.setup.explicit_session_attach = opts.session_id.is_some();
        state.setup.launch_backend = opts.backend;
        state.setup.launch_model = opts.model.clone();
        state.setup.launch_acp_agent = opts.acp_agent.clone();
        state.setup.launch_folder = opts.workspace_root.clone();
        if let Some(backend) = opts.backend {
            state.setup.selected_backend = backend;
        }
        state.setup.selected_model = opts.model.clone();
        state.setup.selected_acp_agent = opts.acp_agent.clone();

        let _ = bridge.send(ClientCommand::GetSettings);

        let initial_list_requested = if let Some(sid) = opts.session_id.clone() {
            if let Some(ws) = opts.workspace_root.clone() {
                let _ = bridge.send(ClientCommand::GetWorkspaceInfo {
                    workspace_root: ws.clone(),
                });
                let _ = bridge.send(ClientCommand::GetWorkspaceTrust {
                    workspace: WorkspaceRef::Path { workspace_root: ws },
                });
            }
            state.select_session(sid.clone());
            let _ = bridge.send(ClientCommand::ListSessions);
            let (rows, cols) = DEFAULT_TERMINAL_GRID;
            for command in commands_for_session(&mut state, &sid, rows, cols) {
                let _ = bridge.send(command);
            }
            true
        } else {
            // Defer eager CreateSession until the local profile snapshot resolves setup entry.
            state.setup.resolving = true;
            state.setup.pending_launch_workspace = opts.workspace_root.clone();
            if opts.workspace_root.is_some() {
                // Keep launch flags scoped to the session; do not overwrite saved defaults silently.
                state.setup.save_as_default = false;
            }
            let _ = bridge.send(ClientCommand::ListSessions);
            true
        };

        let last_applied_surface = state.surface_style;
        let last_applied_theme_mode = state.theme_mode;
        let last_applied_window_opacity = state.appearance.window_opacity;
        crate::backdrop::apply_window_backdrop(
            window,
            last_applied_surface,
            last_applied_window_opacity,
            last_applied_theme_mode,
        );
        let last_applied_rem_size = state.appearance.rem_size_px();
        let left_init = if state.left_pane_open { 1.0 } else { 0.0 };
        let right_init = if state.right_pane_open { 1.0 } else { 0.0 };
        let gauge_init = state.context_gauge.fill_fraction();
        let poller = Self::spawn_event_loop(bridge.wake_handle(), cx);
        let _ = bridge.send(ClientCommand::SetWindowFocus {
            focused: window.is_window_active(),
        });
        cx.observe_window_activation(window, |app, window, _cx| {
            app.window_focused = window.is_window_active();
            app.send(ClientCommand::SetWindowFocus {
                focused: window.is_window_active(),
            });
        })
        .detach();
        let app = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_window, cx| {
            // A window that is already gone has nothing left to stop.
            app.update(cx, |app, cx| {
                app.dismiss_settings_menus();
                if app.state.request_window_close() {
                    app.close_browser_watch();
                    true
                } else {
                    cx.notify();
                    false
                }
            })
            .unwrap_or(true)
        });

        Self {
            bridge,
            window_focused: window.is_window_active(),
            state,
            focus_handle,
            sign_out_cancel_focus,
            context_ring_focus,
            review_list_focus,
            button_key_down: false,
            hovered_link: None,
            pinned_link: None,
            copied_code: None,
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
            pending_file_query: None,
            terminal_areas: HashMap::new(),
            tab_strip_scroll: gpui::ScrollHandle::new(),
            tab_strip_revealed: None,
            code_cell_width: 7.0,
            editor_scroll: ScrollHandle::new(),
            chat_scroll: ScrollHandle::new(),
            transcript_rows: Rc::default(),
            palette_scroll: gpui::UniformListScrollHandle::new(),
            settings_scroll: SettingsSection::ALL
                .into_iter()
                .map(Some)
                .chain([None])
                .map(|page| (page, ScrollHandle::new()))
                .collect(),
            settings_nav: ScrollHandle::new(),
            settings_jump: None,
            settings_target: None,
            settings_nav_position: None,
            permission_scroll: ScrollHandle::new(),
            last_applied_surface,
            last_applied_theme_mode,
            last_applied_window_opacity,
            last_applied_rem_size,
            settings_menu: None,
            provider_account_menu: None,
            side_model_menu_tab: None,
            model_picker_selected: 0,
            model_picker_origin: ModelPickerOrigin::Main,
            model_picker_notice: None,
            model_list_scroll: ScrollHandle::new(),
            branch_menu_scroll: ScrollHandle::new(),
            branch_picker_scroll: ScrollHandle::new(),
            file_scrolls: HashMap::new(),
            review_list_scrolls: HashMap::new(),
            opacity_dragging: false,
            opacity_slider_bounds: Rc::new(RefCell::new(None)),
            project_expand_anims: HashMap::new(),
            project_expand_values: HashMap::new(),
            archived_expand_anim: SmoothValue::new(0.0, PANE_SLIDE_DURATION),
            archived_expand_value: 0.0,
            archived_scroll: ScrollHandle::new(),
            project_drag: None,
            project_header_bounds: Rc::new(RefCell::new(Vec::new())),
            left_threads_scroll_bounds: Rc::new(RefCell::new(None)),
            left_pane_anim: SmoothValue::new(left_init, PANE_SLIDE_DURATION),
            right_pane_anim: SmoothValue::new(right_init, PANE_SLIDE_DURATION),
            activity_anim: SmoothValue::new(0.0, POPUP_ENTER_DURATION),
            tool_chooser_anim: SmoothValue::new(0.0, POPUP_ENTER_DURATION),
            settings_fade: SmoothValue::new(0.0, POPUP_ENTER_DURATION),
            pending_settings_focus_restore: false,
            closing_settings: None,
            right_pane_trigger_bounds: Rc::new(RefCell::new(None)),
            right_pane_plus_bounds: Rc::new(RefCell::new(None)),
            last_tool_chooser_layout: None,
            intro: Default::default(),
            setup_failed: false,
            checking_providers: false,
            setup_check_started: Instant::now(),
            onboarding_anim: SmoothValue::new(0.0, POPUP_ENTER_DURATION),
            onboarding_progress_val: 0.0,
            main_composer_dock_progress: 0.0,
            side_composer_dock_progress: HashMap::new(),
            context_gauge_anim: SmoothValue::new(gauge_init, CONTEXT_RING_DURATION),
            context_ring_fill: gauge_init,
            reasoning_thumb_anim: SmoothValue::new(0.0, REASONING_THUMB_DURATION),
            reasoning_thumb_fraction: 0.0,
            reasoning_dragging: false,
            reasoning_drag_fraction: None,
            reasoning_drag_preview_level: None,
            reasoning_hover_stop: None,
            reasoning_wave_phase: 0.0,
            reasoning_wave_epoch: Instant::now(),
            model_selected_provider: None,
            reasoning_slider_bounds: Rc::new(RefCell::new(None)),
            model_trigger_bounds: Rc::new(RefCell::new(None)),
            side_model_trigger_bounds: Rc::new(RefCell::new(None)),
            last_viewport_height: 0.0,
            left_pane_width_override: None,
            right_pane_width_override: None,
            file_explorer_width_override: None,
            resizing_pane: None,
            last_caret_activity: Instant::now(),
            caret_visible: true,
            composer_layout: Rc::new(RefCell::new(None)),
            composer_scroll: ScrollHandle::new(),
            composer_chips_scroll: ScrollHandle::new(),
            composer_last_viewport: Rc::new(RefCell::new(None)),
            composer_reveal_caret: false,
            composer_selecting: false,
            browser_surface: browser::BrowserSurface::default(),
            _poller: poller,
        }
    }

    fn spawn_event_loop(
        wake: std::sync::Arc<(std::sync::Mutex<u64>, std::sync::Condvar)>,
        cx: &mut Context<Self>,
    ) -> gpui::Task<()> {
        cx.spawn(async move |this, cx| {
            let mut last_wake = 0u64;
            let mut unfinished = false;
            loop {
                if unfinished {
                    cx.background_executor().timer(DRAIN_PAUSE).await;
                    let drained = this.update(cx, |app, cx| {
                        let unfinished = app.drain_bridge_events(true, cx);
                        app.flush_debounced_queries();
                        unfinished
                    });
                    let Ok(more) = drained else {
                        break;
                    };
                    unfinished = more;
                    continue;
                }
                let mut sidebar_delay = None;
                let wait_timeout = this
                    .read_with(cx, |app, _| {
                        if app.state.left_pane_open {
                            sidebar_delay = app.state.next_sidebar_delay(Instant::now());
                        }
                        if app.pending_mention_query.is_some()
                            || app.pending_search_query.is_some()
                            || app.pending_file_query.is_some()
                        {
                            ACTIVE_TICK_TIMEOUT
                        } else if app.state.thinking_started_at.is_some()
                            || (app.state.streaming && app.state.turn_started_at.is_some())
                        {
                            if app.state.appearance.reduced_motion {
                                REDUCED_MOTION_TICK_TIMEOUT
                            } else {
                                ACTIVE_TICK_TIMEOUT
                            }
                        } else if !app.state.appearance.reduced_motion
                            && !matches!(
                                app.state.key_target(),
                                KeyTarget::Terminal
                                    | KeyTarget::BrowserPage
                                    | KeyTarget::Confirmation
                                    | KeyTarget::ActivityTrigger
                                    | KeyTarget::ActivityPanel
                                    | KeyTarget::MessageAction
                            )
                        {
                            CARET_BLINK_INTERVAL
                        } else {
                            IDLE_WAKE_TIMEOUT
                        }
                    })
                    .unwrap_or(IDLE_WAKE_TIMEOUT);

                let wait_timeout = wait_timeout.min(sidebar_delay.unwrap_or(wait_timeout));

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

                let drained = this.update(cx, |app, cx| {
                    if sidebar_delay.is_some_and(|delay| delay <= wait_timeout) {
                        cx.notify();
                    }
                    let unfinished = app.drain_bridge_events(false, cx);
                    app.flush_debounced_queries();
                    let next_caret = caret_is_visible(
                        app.last_caret_activity,
                        Instant::now(),
                        app.state.appearance.reduced_motion,
                    );
                    if next_caret != app.caret_visible
                        && !(app.state.setup.open && app.state.setup.step == SetupStep::Welcome)
                    {
                        app.caret_visible = next_caret;
                        cx.notify();
                    }
                    unfinished
                });
                let Ok(more) = drained else {
                    break;
                };
                unfinished = more;
            }
        })
    }

    /// One line per prompt with how long its reply took to show. Numbers only.
    fn log_turn_timing(&mut self) {
        let Some(t) = self.state.take_turn_timing() else {
            return;
        };
        let ms = |at: Instant| u64::try_from((at - t.sent).as_millis()).unwrap_or(u64::MAX);
        tracing::info!(
            turn_seq = t.turn_seq,
            first_text_ms = t.first_text.map(ms),
            painted_ms = t.painted.map(ms),
            completed_ms = t.completed.map(ms),
            "chat timing"
        );
    }

    /// Processes events for a short time. Returns `true` if some are left. `unfinished` is
    /// what the call before returned.
    fn drain_bridge_events(&mut self, unfinished: bool, cx: &mut Context<Self>) -> bool {
        let mut projects_listed = false;
        let started = Instant::now();
        let mut changed = unfinished;
        let left = loop {
            if started.elapsed() >= DRAIN_BUDGET {
                break true;
            }
            // Before the next event, so that output does not pile up faster than it is shown.
            if self
                .state
                .right_pane
                .process_queued_output(TERMINAL_SLICE_BYTES)
            {
                changed = true;
                continue;
            }
            let Some(event) = self.bridge.try_recv_bridge_event() else {
                break false;
            };
            changed = true;
            match event {
                BridgeEvent::Disconnected(reason) => self.state.disconnect(reason),
                BridgeEvent::Envelope(envelope) => {
                    projects_listed |= matches!(envelope.event, ServerEvent::SessionList { .. })
                        && self.state.settings.open
                        && self.state.settings.section == SettingsSection::Projects;
                    self.apply_envelope(*envelope);
                }
            }
        };
        self.log_turn_timing();
        self.flush_provider_login_effects(cx);
        if self.state.disconnected.is_none()
            && self.setup_check_started.elapsed() >= Duration::from_secs(10)
        {
            if self.state.setup.resolving && !self.setup_failed {
                self.setup_failed = true;
                changed = true;
            }
            if self.checking_providers {
                let replied = self.state.setup.provider_health.iter();
                if replied.clone().any(|entry| entry.sign_in_checking) {
                    // The daemon answered; only a CLI is slow.
                    self.checking_providers = false;
                } else {
                    self.provider_check_failed();
                }
                changed = true;
            }
        }
        if projects_listed {
            self.probe_projects(cx);
        }
        if changed
            || self.state.thinking_started_at.is_some()
            || (self.state.streaming && self.state.turn_started_at.is_some())
        {
            cx.notify();
        }
        left
    }

    pub(crate) fn flush_provider_login_commands(&mut self) {
        for cmd in self.state.provider_login.take_commands() {
            self.send(cmd);
        }
    }

    pub(crate) fn flush_provider_login_effects(&mut self, cx: &mut Context<Self>) {
        if let Some(url) = self.state.provider_login.take_open_url() {
            cx.open_url(url.expose());
        }
        if let Some(text) = self.state.provider_login.take_copy_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text.into_inner()));
        }
    }

    fn apply_envelope(&mut self, envelope: EventEnvelope) {
        let seq = envelope.seq;
        let previous = self.state.active_session_id.clone();
        let merged = matches!(envelope.event, ServerEvent::WorktreeMerged { .. });
        let is_session_changes = matches!(envelope.event, ServerEvent::SessionChanges { .. });
        let is_branch_changes = matches!(envelope.event, ServerEvent::BranchChanges { .. });
        let is_pulls_updated = matches!(envelope.event, ServerEvent::SessionPullsUpdated { .. });
        let is_turn_completed = matches!(envelope.event, ServerEvent::TurnCompleted);
        let refresh_changes = matches!(
            envelope.event,
            ServerEvent::TurnCompleted
                | ServerEvent::WorktreeStatusChanged { .. }
                | ServerEvent::WorktreeList { .. }
                | ServerEvent::WorktreeMerged { .. }
        ) || matches!(
            &envelope.event,
            ServerEvent::TurnSummary { summary } if summary.is_meaningful_coding_turn()
        );
        let activated_worktree_session = match &envelope.event {
            ServerEvent::WorktreeStatusChanged { worktree }
                if worktree.status == WorktreeStatus::Active =>
            {
                Some(worktree.session_id.clone())
            }
            _ => None,
        };
        let created = matches!(envelope.event, ServerEvent::SessionCreated { .. });
        let extensions_changed = matches!(envelope.event, ServerEvent::SkillSaved { .. })
            || (matches!(envelope.event, ServerEvent::SettingsReloaded { .. })
                && self.state.settings.shows_extensions());
        let filtered_memory_saved = matches!(
            envelope.event,
            ServerEvent::MemoryChanged {
                change: MemoryChange::Saved,
                ..
            }
        ) && !self.state.settings.memory_filter.trim().is_empty();
        let is_session_list = matches!(envelope.event, ServerEvent::SessionList { .. });
        let previous_root = is_session_list.then(|| self.state.workspace_root.clone());
        let was_awaiting_initial = self.state.awaiting_initial_workspace;
        if self.state.setup.resolving
            && matches!(
                envelope.event,
                ServerEvent::CommandRejected { .. } | ServerEvent::Error { .. }
            )
        {
            self.setup_failed = true;
        }
        if self.checking_providers {
            match envelope.event {
                // The check runs until no CLI reports one of its own.
                ServerEvent::ProviderHealthUpdated { ref providers } => {
                    self.checking_providers = providers.iter().any(|entry| entry.sign_in_checking);
                }
                ServerEvent::CommandRejected { .. } | ServerEvent::Error { .. } => {
                    self.provider_check_failed();
                }
                _ => {}
            }
        }
        let is_picker_refresh_event = matches!(
            envelope.event,
            ServerEvent::ProviderHealthUpdated { .. }
                | ServerEvent::ProviderModelsUpdated { .. }
                | ServerEvent::SettingsSnapshot { .. }
                | ServerEvent::SettingsReloaded { .. }
        );
        self.state.apply_event(envelope);
        if is_picker_refresh_event
            && (self.state.model_menu_open || self.side_model_menu_tab.is_some())
        {
            let row_count = self.visible_model_rows().len();
            self.model_picker_selected = clamp_picker_index(self.model_picker_selected, row_count);
        }
        for cmd in self.state.take_git_commands() {
            if let ClientCommand::ListCheckoutBranches { session_id } = &cmd {
                let sid = session_id.clone();
                if !self.send(cmd) {
                    self.state.fail_branch_list_send(&sid);
                }
            } else {
                self.send(cmd);
            }
        }
        for cmd in self.state.take_backend_commands() {
            self.send(cmd);
        }
        for cmd in self.state.take_connection_commands() {
            if !self.send(cmd) {
                self.state.connections.apply_send_failure();
            }
        }
        self.flush_provider_login_commands();
        if self.state.setup.deferred_launch_ready {
            self.state.setup.deferred_launch_ready = false;
            if let Some(ws) = self.state.setup.pending_launch_workspace.take() {
                self.send(ClientCommand::GetWorkspaceInfo {
                    workspace_root: ws.clone(),
                });
                self.send(ClientCommand::GetWorkspaceTrust {
                    workspace: WorkspaceRef::Path {
                        workspace_root: ws.clone(),
                    },
                });
                self.state.awaiting_session_create = true;
                let (backend, model, acp_agent) = if self.state.pending_draft_backend_sync {
                    self.state.pending_draft_backend_sync = false;
                    (
                        Some(self.state.active_backend),
                        self.state.model.clone(),
                        self.state.acp_agent.clone(),
                    )
                } else {
                    (
                        self.launch_backend,
                        self.launch_model.clone(),
                        self.launch_acp_agent.clone(),
                    )
                };
                self.send(ClientCommand::CreateSession {
                    account: None,
                    workspace_root: ws,
                    title: None,
                    backend,
                    model,
                    autonomy_mode: self.launch_mode,
                    acp_agent,
                    reasoning_effort: self.state.reasoning_effort.clone(),
                });
            }
        }
        if self.state.setup.session_confirmed
            && self.state.setup.status_save_error.is_none()
            && self.state.setup.awaiting_status_save.is_none()
        {
            if self.state.setup.manual_reopen {
                self.state.setup.session_confirmed = false;
                self.state.close_setup_preserving_session();
            } else if let Some(cmd) = self
                .state
                .build_save_setup_status_command(SetupStatus::Complete)
            {
                self.send(cmd);
            }
        }
        let active = self.state.active_session_id.clone();
        if is_session_list
            && was_awaiting_initial
            && active != previous
            && let Some(session_id) = active.clone()
        {
            self.load_session(&session_id);
        } else if previous_root.is_some_and(|root| root != self.state.workspace_root)
            && self.state.has_workspace()
        {
            self.send(ClientCommand::GetWorkspaceInfo {
                workspace_root: self.state.workspace_root.clone(),
            });
            self.send(ClientCommand::GetWorkspaceTrust {
                workspace: WorkspaceRef::Path {
                    workspace_root: self.state.workspace_root.clone(),
                },
            });
        }
        if filtered_memory_saved && let Some(session_id) = active.clone() {
            let cmd = self.state.settings.build_list_memories_command(&session_id);
            self.send(cmd);
        }
        if extensions_changed && let Some(session_id) = active.clone() {
            let cmd = self
                .state
                .settings
                .build_refresh_extensions_command(&session_id);
            self.send(cmd);
        }
        if created
            && active != previous
            && let Some(session_id) = active.clone()
        {
            self.send(ClientCommand::SubscribeSession {
                session_id: session_id.clone(),
                last_seen_seq: seq,
            });
            let (rows, cols) = self.terminal_grid();
            let mut commands = commands_for_session(&mut self.state, &session_id, rows, cols);
            // A new session has no history to send again.
            commands.retain(|command| !matches!(command, ClientCommand::ResyncSession { .. }));
            self.send_commands(commands);
            if !self.initial_list_requested {
                self.initial_list_requested = true;
                self.send(ClientCommand::ListSessions);
            }
        }
        if merged && let Some(session_id) = active {
            self.send(ClientCommand::ListWorktrees { session_id });
        }
        if is_branch_changes && let Some(cmd) = self.state.take_branch_detail() {
            self.send(cmd);
        }
        if is_session_changes && let Some(cmd) = self.state.take_detail_refresh() {
            self.send(cmd);
        }
        if is_session_changes && let Some(cmd) = self.state.take_trailing_changes_refresh() {
            self.send(cmd);
        } else if refresh_changes
            && self.state.active_session_id.is_some()
            && let Some(cmd) = self.state.request_summary_refresh()
        {
            self.send(cmd);
        }
        if refresh_changes
            && self.state.active_session_id.is_some()
            && let Some(cmd) = self.state.request_branch_refresh()
        {
            self.send(cmd);
        }
        if self.state.active_session_id.is_some()
            && (is_pulls_updated
                || (is_turn_completed
                    && (!self.state.pulls.is_empty() || self.state.pull_discovery_enabled)))
        {
            let cmd = self.state.request_pulls(false);
            self.send(cmd);
        }
        if let Some(wt_session_id) = activated_worktree_session
            && self.state.active_session_id.as_deref() == Some(wt_session_id.as_str())
            && self
                .state
                .pending_worktree_prompt
                .as_ref()
                .is_some_and(|p| p.session_id == wt_session_id)
            && let Some(pending) = self.state.pending_worktree_prompt.take()
            && !self.send(ClientCommand::SendPrompt {
                session_id: pending.session_id.clone(),
                content: pending.content.clone(),
            })
        {
            self.state.restore_pending_worktree_prompt(
                pending,
                "Could not send prompt to the new worktree; your draft was restored.".to_string(),
            );
        }
        // The worktree was found while its tab is open.
        if self.state.right_pane_open
            && self.state.right_pane.is_showing_tab(RightPaneTab::Diffs)
            && let Some(worktree_id) = self.state.active_worktree_id.clone()
            && !self.state.right_pane.active_diffs().awaits(&worktree_id)
        {
            self.state
                .right_pane
                .active_diffs_mut()
                .expect_worktree(Some(worktree_id.clone()));
            self.send(ClientCommand::GetWorktreeDiff { worktree_id });
        }
    }

    /// Sends `command`, or tells the user that it could not be sent.
    pub(crate) fn send(&mut self, command: ClientCommand) -> bool {
        let result = if self.state.disconnected.is_some() {
            Err("not connected".to_string())
        } else {
            self.bridge.send(command).map_err(|err| err.to_string())
        };
        if let Err(reason) = &result {
            self.state.status_message = Some(format!("Rejected: could not send ({reason})"));
        }
        result.is_ok()
    }

    pub(crate) fn open_permission_review(&mut self, cx: &mut Context<Self>) {
        self.state.open_permission_review();
        self.permission_scroll = ScrollHandle::new();
        cx.notify();
    }

    pub(crate) fn close_permission_review(&mut self, cx: &mut Context<Self>) {
        self.state.close_permission_review();
        cx.notify();
    }

    pub(crate) fn approve_pending_permission(
        &mut self,
        request_id: &str,
        scope: zeal_protocol::PermissionScope,
        cx: &mut Context<Self>,
    ) {
        if let Some(cmd) = self.state.approve_pending_command(request_id, scope) {
            self.send(cmd);
            cx.notify();
        }
    }

    pub(crate) fn deny_pending_permission(&mut self, request_id: &str, cx: &mut Context<Self>) {
        if let Some(cmd) = self.state.deny_pending_command(request_id) {
            self.send(cmd);
            cx.notify();
        }
    }

    pub(crate) fn stop_turn(&mut self, cx: &mut Context<Self>) {
        if let Some(command) = self.state.stop_turn()
            && !self.send(command.clone())
            && let ClientCommand::CancelTurn { session_id } = command
        {
            self.state.clear_pending_cancel(&session_id);
        }
        cx.notify();
    }

    pub(crate) fn retry_turn(&mut self, cx: &mut Context<Self>) {
        if let Some(command) = self.state.retry_turn()
            && !self.send(command)
        {
            self.state.recovery_sent = false;
        }
        cx.notify();
    }

    pub(crate) fn continue_turn(&mut self, cx: &mut Context<Self>) {
        if let Some(command) = self.state.continue_turn()
            && !self.send(command)
        {
            self.state.recovery_sent = false;
        }
        cx.notify();
    }

    /// Opens the model menu. A choice of another provider hands the conversation over.
    pub(crate) fn open_provider_menu(&mut self, cx: &mut Context<Self>) {
        self.open_model_picker(ModelPickerOrigin::Main);
        cx.notify();
    }

    /// The checkout button. Without a chat there is no checkout to list yet, so it only
    /// chooses where the first prompt runs.
    pub(crate) fn toggle_branch_picker(&mut self, cx: &mut Context<Self>) {
        if self.state.branch_picker.take().is_none() {
            if self.state.active_session_id.is_none() {
                let next = match self.state.checkout_mode {
                    CheckoutMode::Local => CheckoutMode::Worktree,
                    CheckoutMode::Worktree => CheckoutMode::Local,
                };
                self.state.set_checkout_mode(next);
            } else {
                let command = self.state.open_branch_picker();
                if let Some(picker) = self.state.branch_picker.as_ref() {
                    self.side_model_menu_tab = None;
                    let selected = picker.selected;
                    let matches_len = picker.matches().len();
                    if selected > 0 && selected < matches_len {
                        self.branch_picker_scroll.scroll_to_item(selected);
                    } else {
                        self.branch_picker_scroll
                            .set_offset(point(px(0.0), px(0.0)));
                    }
                }
                if let Some(command) = command
                    && let ClientCommand::ListCheckoutBranches { session_id } = &command
                {
                    let sid = session_id.clone();
                    if !self.send(command) {
                        self.state.fail_branch_list_send(&sid);
                    }
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn activate_branch_row(&mut self, index: usize, cx: &mut Context<Self>) {
        let was_new_worktree = self
            .state
            .branch_picker
            .as_ref()
            .is_some_and(|p| p.new_worktree);
        if let Some(command) = self.state.activate_branch_row(index)
            && !self.send(command)
        {
            self.state.worktree_pending = false;
            self.state.branch_picker = None;
        } else if let Some(picker) = self.state.branch_picker.as_ref()
            && picker.new_worktree != was_new_worktree
        {
            let selected = picker.selected;
            if selected > 0 && selected < picker.matches().len() {
                self.branch_picker_scroll.scroll_to_item(selected);
            } else {
                self.branch_picker_scroll
                    .set_offset(point(px(0.0), px(0.0)));
            }
        }
        cx.notify();
    }

    pub(crate) fn activate_branch_target(
        &mut self,
        scope: &crate::branch_picker::BranchPickerScope,
        target: crate::branch_picker::BranchRowTarget,
        cx: &mut Context<Self>,
    ) {
        let was_new_worktree = self
            .state
            .branch_picker
            .as_ref()
            .is_some_and(|p| p.new_worktree);
        if let Some(command) = self.state.activate_branch_target(scope, target)
            && !self.send(command)
        {
            self.state.worktree_pending = false;
            self.state.branch_picker = None;
        } else if let Some(picker) = self.state.branch_picker.as_ref()
            && picker.new_worktree != was_new_worktree
        {
            let selected = picker.selected;
            if selected > 0 && selected < picker.matches().len() {
                self.branch_picker_scroll.scroll_to_item(selected);
            } else {
                self.branch_picker_scroll
                    .set_offset(point(px(0.0), px(0.0)));
            }
        }
        cx.notify();
    }

    /// Opens the main or side model picker with clean highlight, search, and notice state.
    pub(crate) fn open_model_picker(&mut self, origin: ModelPickerOrigin) {
        let _ = self.state.dismiss_tool_chooser(false);
        self.model_picker_origin = origin;
        self.model_picker_selected = 0;
        self.model_picker_notice = None;
        self.state.model_search_query.clear();
        self.state.autonomy_menu_open = false;
        self.state.account_menu_open = false;
        self.state.slash_open = false;
        self.state.mention_suggestions.clear();
        let _ = self.state.dismiss_transient_activity();
        self.reasoning_dragging = false;
        self.reasoning_drag_fraction = None;
        self.reasoning_drag_preview_level = None;
        self.reasoning_hover_stop = None;
        match origin {
            ModelPickerOrigin::Main => {
                self.state.model_menu_open = true;
                self.side_model_menu_tab = None;
            }
            ModelPickerOrigin::Side(tab_id) => {
                self.state.model_menu_open = false;
                self.side_model_menu_tab = Some(tab_id);
                self.state.right_pane.activate_tab_id(tab_id);
            }
        }
        self.model_selected_provider = Some(self.picker_spec().provider);
        self.model_list_scroll.set_offset(point(px(0.0), px(0.0)));
        let needs_model_check = self.state.api_models_unchecked()
            || self.state.available_backends.iter().any(|entry| {
                entry.available
                    && (matches!(entry.backend, BackendKind::Claude | BackendKind::Codex)
                        || (entry.backend == BackendKind::Acp
                            && entry.acp_agent.as_deref() == Some("agy")))
                    && !self
                        .state
                        .provider_models
                        .iter()
                        .any(|p| p.backend == entry.backend)
            });
        if needs_model_check && !self.checking_providers {
            self.check_agents();
        }
    }

    pub(crate) fn picker_groups(&self) -> Vec<crate::models::ProviderGroup> {
        match self.side_model_menu_tab {
            Some(tab_id) => self.state.side_model_groups(tab_id),
            None => self.state.visible_model_groups(),
        }
    }

    pub(crate) fn picker_spec(&self) -> ModelSpec {
        match self.side_model_menu_tab {
            Some(tab_id) => self.state.side_model_spec(tab_id),
            None => self.state.active_model_spec(),
        }
    }

    pub(crate) fn picker_reasoning(&self) -> Option<ReasoningLevel> {
        match self.side_model_menu_tab {
            Some(tab_id) => self.state.side_reasoning_level(tab_id),
            None => self.state.active_reasoning_level(),
        }
    }

    pub(crate) fn picker_locked(&self) -> bool {
        self.side_model_menu_tab.is_none() && self.state.streaming
    }

    /// Dismisses whichever model picker is open, clears transient picker state, and
    /// optionally restores keyboard focus to the originating composer.
    pub(crate) fn dismiss_model_picker(&mut self, restore_focus: bool) {
        let effective_origin = match self.side_model_menu_tab {
            Some(tab_id) => ModelPickerOrigin::Side(tab_id),
            None => self.model_picker_origin,
        };
        self.state.model_menu_open = false;
        self.side_model_menu_tab = None;
        self.state.model_search_query.clear();
        self.model_picker_selected = 0;
        self.model_picker_notice = None;
        self.model_picker_origin = ModelPickerOrigin::Main;
        self.reasoning_dragging = false;
        self.reasoning_drag_fraction = None;
        self.reasoning_drag_preview_level = None;
        self.reasoning_hover_stop = None;
        if restore_focus {
            match effective_origin {
                ModelPickerOrigin::Side(_)
                    if self.state.right_pane_open
                        && self.state.right_pane.is_showing_tab(RightPaneTab::SideChat) =>
                {
                    self.state.input_focus = InputFocus::SideChatInput;
                }
                _ => {
                    self.state.focus_composer();
                }
            }
        }
    }

    fn visible_model_rows(&self) -> Vec<VisibleModelRow> {
        let all_groups = self.picker_groups();
        let search_query = self.state.model_search_query.trim();
        let visible_groups = if search_query.is_empty() {
            all_groups
        } else {
            filter_provider_groups(&all_groups, search_query)
        };
        flatten_visible_models(&visible_groups)
    }

    /// Connects again without blocking the window. Starting a daemon takes seconds.
    pub(crate) fn reconnect_daemon(&mut self, cx: &mut Context<Self>) {
        if self.no_daemon
            || !self.state.can_reconnect
            || self.state.reconnecting
            || self.state.disconnected.is_none()
        {
            return;
        }
        self.state.reconnecting = true;
        cx.notify();
        let paths = self.reconnect_paths.clone();
        let exe_path = self.reconnect_exe_path.clone();
        cx.spawn(async move |this, cx| {
            let connected = cx
                .background_executor()
                .spawn(async move { GuiBridge::connect_daemon(paths, exe_path) })
                .await;
            let _ = this.update(cx, |app, cx| app.finish_reconnect(connected, cx));
        })
        .detach();
    }

    fn finish_reconnect(
        &mut self,
        connected: Result<GuiBridge, crate::GuiError>,
        cx: &mut Context<Self>,
    ) {
        match connected {
            Ok(new_bridge) => {
                let wake = new_bridge.wake_handle();
                self.bridge = new_bridge;
                self.send(ClientCommand::SetWindowFocus {
                    focused: self.window_focused,
                });
                self._poller = Self::spawn_event_loop(wake, cx);
                self.setup_failed = false;
                self.state.connection_restored();
                self.state.right_pane.forget_terminals();
                self.state.forget_browser();
                for diffs in self.state.right_pane.iter_diffs_mut() {
                    diffs.mark_outdated();
                }
                self.send(ClientCommand::GetSettings);
                self.check_agents();
                self.send(ClientCommand::ListSessions);
                if let Some(session_id) = self.state.active_session_id.clone() {
                    self.load_session(&session_id);
                } else if self.state.has_workspace()
                    && !self.state.setup.open
                    && !self.state.setup.resolving
                {
                    // The draft belongs to the session that is created now.
                    let draft = self.state.take_composer_draft();
                    self.create_new_session(cx);
                    self.state.restore_composer_draft(draft);
                }
            }
            Err(err) => {
                self.state.reconnecting = false;
                self.state.can_reconnect = err.can_reconnect();
                self.state.disconnected = Some(err.recovery_guidance());
            }
        }
        cx.notify();
    }

    fn flush_debounced_queries(&mut self) {
        let now = Instant::now();
        if let Some((query_session_id, query, due)) = self.pending_mention_query.clone()
            && now >= due
        {
            self.pending_mention_query = None;
            if query_session_id == self.state.active_session_id
                && !self.state.replaying
                && !self.state.session_switch_failed
                && let Some(session_id) = self.state.active_session_id.clone()
            {
                let sent = self.bridge.send(ClientCommand::ResolveMentionQuery {
                    session_id: session_id.clone(),
                    query: query.clone(),
                    limit: 12,
                });
                if sent.is_ok() {
                    self.state.mark_mention_query_in_flight(&session_id, &query);
                }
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
        if let Some((query, due)) = self.pending_file_query.clone()
            && now >= due
        {
            self.pending_file_query = None;
            if self.state.palette.is_open()
                && let Some(session_id) = self.state.active_session_id.clone()
            {
                let sent = self.bridge.send(ClientCommand::ResolveMentionQuery {
                    session_id: session_id.clone(),
                    query: query.clone(),
                    limit: PALETTE_FILE_LIMIT,
                });
                if sent.is_ok() {
                    self.state.note_mention_query_sent(&session_id, &query);
                }
            }
        }
    }

    pub(crate) fn schedule_mention_refresh(&mut self) {
        if let Some(prefix) = self.state.active_mention_prefix() {
            let owned = prefix.to_string();
            self.pending_mention_query = Some((
                self.state.active_session_id.clone(),
                owned,
                Instant::now() + MENTION_DEBOUNCE,
            ));
        } else {
            self.pending_mention_query = None;
            self.state.mention_suggestions.clear();
            self.state.mention_selected = 0;
            self.state.clear_mention_query_in_flight();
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
        if !self.state.has_workspace() {
            self.open_new_project_modal(cx);
            return;
        }
        let ws = self.state.workspace_root.clone();
        self.create_new_session_in_workspace(ws, cx);
    }

    pub(crate) fn create_new_session_in_workspace(
        &mut self,
        workspace_root: String,
        cx: &mut Context<Self>,
    ) {
        if workspace_root.trim().is_empty() {
            self.open_new_project_modal(cx);
            return;
        }
        if self.state.can_reuse_active_blank_session(&workspace_root) {
            if self.state.settings.open && !self.try_close_settings() {
                cx.notify();
                return;
            }
            self.state.focus_composer();
            cx.notify();
            return;
        }
        let create_cmd = self.state.new_session_command(workspace_root.clone());

        self.state.workspace_root = workspace_root.clone();
        self.composer_selecting = false;
        self.pending_mention_query = None;
        self.state.begin_new_session();
        self.initial_list_requested = false;
        self.send(ClientCommand::GetWorkspaceInfo { workspace_root });
        if !self.send(create_cmd) {
            self.state.awaiting_session_create = false;
            self.state.mark_session_switch_failed();
        }
        cx.notify();
    }

    pub(crate) fn copy_project_name(&mut self, display_name: String, cx: &mut Context<Self>) {
        self.state.left_pane.close_project_menu();
        cx.write_to_clipboard(ClipboardItem::new_string(display_name.clone()));
        self.state.status_message = Some(format!(
            "Copied \"{}\"",
            self.state.shown_name(&sanitize_single_line(&display_name))
        ));
        cx.notify();
    }

    pub(crate) fn open_project_in_explorer(
        &mut self,
        workspace_root: &str,
        cx: &mut Context<Self>,
    ) {
        self.state.left_pane.close_project_menu();
        #[cfg(target_os = "windows")]
        let res = std::process::Command::new("explorer")
            .arg(workspace_root)
            .spawn();
        #[cfg(target_os = "macos")]
        let res = std::process::Command::new("open")
            .arg(workspace_root)
            .spawn();
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let res = std::process::Command::new("xdg-open")
            .arg(workspace_root)
            .spawn();
        if let Err(err) = res {
            self.state.status_message = Some(format!("Could not open folder: {err}"));
        }
        cx.notify();
    }

    pub(crate) fn request_delete_project(
        &mut self,
        workspace_root: String,
        cx: &mut Context<Self>,
    ) {
        self.state.left_pane.close_project_menu();
        let display_name = self.state.left_pane.project_display_name(&workspace_root);
        let target_norm = workspace_root.replace('\\', "/").to_lowercase();
        let session_ids: Vec<String> = self
            .state
            .sessions
            .iter()
            .filter(|s| s.workspace_root.replace('\\', "/").to_lowercase() == target_norm)
            .map(|s| s.session_id.clone())
            .collect();
        self.state
            .request_confirmation(PendingConfirmation::DeleteProject {
                workspace_root,
                display_name,
                session_ids,
            });
        cx.notify();
    }

    pub(crate) fn switch_to_session(&mut self, session_id: String, cx: &mut Context<Self>) {
        self.composer_selecting = false;
        self.pending_mention_query = None;
        self.state.select_session(session_id.clone());
        self.load_session(&session_id);
        cx.notify();
    }

    pub(crate) fn rename_session(
        &mut self,
        session_id: String,
        title: String,
        cx: &mut Context<Self>,
    ) {
        let trimmed = title.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        self.send(ClientCommand::RenameSession {
            session_id,
            title: trimmed,
        });
        cx.notify();
    }

    pub(crate) fn start_titlebar_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session_id) = self.state.active_session_id.clone() else {
            return;
        };
        let current_title = self.state.session_title.clone();
        self.focus_handle.focus(window);
        self.state
            .left_pane
            .start_rename(session_id, &current_title);
        self.state.titlebar_renaming = true;
        self.state.input_focus = InputFocus::ThreadRename;
        self.last_caret_activity = Instant::now();
        self.caret_visible = true;
        cx.notify();
    }

    pub(crate) fn commit_thread_rename(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.state.left_pane.renaming_session_id.take() else {
            self.state.titlebar_renaming = false;
            return;
        };
        let draft = std::mem::take(&mut self.state.left_pane.rename_draft);
        self.state.titlebar_renaming = false;
        self.state.input_focus = InputFocus::Composer;
        let trimmed = draft.trim();
        if !trimmed.is_empty() {
            if self.state.active_session_id.as_deref() == Some(session_id.as_str()) {
                self.state.session_title = trimmed.to_string();
            }
            self.rename_session(session_id, trimmed.to_string(), cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn pin_session(&mut self, session_id: String, pinned: bool, cx: &mut Context<Self>) {
        self.state.left_pane.close_thread_menu();
        self.send(ClientCommand::PinSession { session_id, pinned });
        cx.notify();
    }

    pub(crate) fn archive_session(
        &mut self,
        session_id: String,
        archived: bool,
        cx: &mut Context<Self>,
    ) {
        self.state.left_pane.close_thread_menu();
        let archiving_active =
            archived && self.state.active_session_id.as_deref() == Some(session_id.as_str());
        let next_session = if archiving_active {
            self.state
                .sessions
                .iter()
                .find(|s| s.session_id != session_id && !s.archived)
                .map(|s| s.session_id.clone())
        } else {
            None
        };
        self.send(ClientCommand::ArchiveSession {
            session_id,
            archived,
        });
        if let Some(next_id) = next_session {
            self.switch_to_session(next_id, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn assign_session_to_project(
        &mut self,
        session_id: String,
        workspace_root: String,
        cx: &mut Context<Self>,
    ) {
        self.state.left_pane.close_thread_menu();
        let trimmed = workspace_root.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        self.send(ClientCommand::MoveSessionWorkspace {
            session_id,
            workspace_root: trimmed,
        });
        cx.notify();
    }

    pub(crate) fn browse_and_assign_session_to_project(
        &mut self,
        session_id: String,
        cx: &mut Context<Self>,
    ) {
        self.state.left_pane.close_thread_menu();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose project folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let ws_root = path.to_string_lossy().into_owned();
            let _ = this.update(cx, |app, cx| {
                app.assign_session_to_project(session_id, ws_root, cx);
            });
        })
        .detach();
    }

    pub(crate) fn delete_session(&mut self, session_id: String, cx: &mut Context<Self>) {
        self.state.left_pane.close_thread_menu();
        if self.state.left_pane.renaming_session_id.as_deref() == Some(session_id.as_str()) {
            self.state.left_pane.cancel_rename();
        }
        let deleting_active = self.state.active_session_id.as_deref() == Some(session_id.as_str());
        let next_session = if deleting_active {
            self.state
                .sessions
                .iter()
                .find(|s| s.session_id != session_id)
                .map(|s| s.session_id.clone())
        } else {
            None
        };
        // Before the session is gone, which the daemon needs to know it.
        if self.state.visible_browser_session() == Some(session_id.as_str()) {
            self.close_browser_watch();
        }
        self.send(ClientCommand::DeleteSession { session_id });
        if deleting_active {
            if let Some(next_id) = next_session {
                self.switch_to_session(next_id, cx);
            } else {
                self.state.active_session_id = None;
                self.create_new_session(cx);
            }
        } else {
            cx.notify();
        }
    }

    pub(crate) fn navigate_back(&mut self, cx: &mut Context<Self>) {
        if let Some(sid) = self.state.navigate_back() {
            self.composer_selecting = false;
            self.pending_mention_query = None;
            self.load_session(&sid);
            cx.notify();
        }
    }

    pub(crate) fn navigate_forward(&mut self, cx: &mut Context<Self>) {
        if let Some(sid) = self.state.navigate_forward() {
            self.composer_selecting = false;
            self.pending_mention_query = None;
            self.load_session(&sid);
            cx.notify();
        }
    }

    fn load_session(&mut self, session_id: &str) {
        let (rows, cols) = self.terminal_grid();
        let commands = commands_for_session(&mut self.state, session_id, rows, cols);
        if !self.send_commands(commands) {
            self.state.mark_session_switch_failed();
        }
    }

    pub(crate) fn set_autonomy_mode(&mut self, mode: AutonomyMode, cx: &mut Context<Self>) {
        self.state.autonomy_menu_open = false;
        if mode == AutonomyMode::AutoWorkspace && !self.state.auto_mode_acknowledged {
            self.state
                .request_confirmation(PendingConfirmation::EnableAutoMode {
                    session_id: self.state.active_session_id.clone(),
                });
            cx.notify();
            return;
        }
        if let Some(session_id) = self.state.active_session_id.clone() {
            self.send(ClientCommand::SetAutonomyMode { session_id, mode });
        } else {
            self.state.autonomy_mode = mode;
        }
        cx.notify();
    }

    pub(crate) fn select_model_spec(&mut self, spec: &ModelSpec, cx: &mut Context<Self>) {
        if let Some(tab_id) = self.side_model_menu_tab {
            match self.state.select_side_model(tab_id, spec) {
                Ok(()) => self.dismiss_model_picker(true),
                Err(reason) => self.model_picker_notice = Some(reason),
            }
            cx.notify();
            return;
        }
        let reselect = crate::models::is_current_selection(
            spec,
            self.state.active_backend,
            self.state.model.as_deref(),
            self.state.acp_agent.as_deref(),
            self.state.reasoning_effort.as_deref(),
        );
        match classify_model_selection(self.state.streaming, reselect) {
            ModelSelectionOutcome::BlockedStreaming => {
                self.model_picker_notice = Some(STREAMING_MODEL_SWITCH_NOTICE.to_string());
                cx.notify();
                return;
            }
            ModelSelectionOutcome::ReselectCurrent => {
                self.dismiss_model_picker(true);
                cx.notify();
                return;
            }
            ModelSelectionOutcome::Switch => {}
        }

        let prev_backend = self.state.active_backend;
        self.state.snapshot_backend();
        let clamped = self.state.effort_for_switch(spec);
        let wire_effort = clamped.map(|lvl| lvl.as_wire_str().to_string());
        let wire_model = if spec.id.is_empty() {
            None
        } else {
            Some(spec.id.clone())
        };
        let wire_acp = spec.acp_agent.clone();

        // Optimistically update local state so the bottom reasoning slider morphs smoothly right away.
        self.state.active_backend = spec.backend;
        self.state.model = wire_model.clone();
        self.state.acp_agent = wire_acp.clone();
        self.state.reasoning_effort = wire_effort.clone();
        if prev_backend != spec.backend {
            // Another agent starts on its default account.
            self.state.set_account(None);
        }
        self.state.sync_context_window_for_active_model();
        self.dismiss_model_picker(true);

        if let Some(session_id) = self.state.active_session_id.clone() {
            let needs_handoff = prev_backend != spec.backend && !self.state.blocks.is_empty();
            if needs_handoff {
                self.send(ClientCommand::SwitchBackend {
                    session_id,
                    target_backend: spec.backend,
                    target_model: wire_model,
                    target_acp_agent: wire_acp,
                    target_reasoning_effort: wire_effort,
                    reason: Some("Switched via model selector".to_string()),
                    target_account: None,
                });
            } else {
                self.send(ClientCommand::SetSessionBackend {
                    session_id,
                    backend: spec.backend,
                    model: wire_model,
                    acp_agent: wire_acp,
                    reasoning_effort: wire_effort,
                });
            }
        } else {
            self.state.mark_draft_backend_dirty();
        }
        cx.notify();
    }

    pub(crate) fn commit_reasoning_level(
        &mut self,
        level: Option<ReasoningLevel>,
        cx: &mut Context<Self>,
    ) {
        if let Some(lvl) = level {
            let spec = self.picker_spec();
            if spec.supported_reasoning.len() < 2 || !spec.supported_reasoning.contains(&lvl) {
                return;
            }
        }
        if let Some(tab_id) = self.side_model_menu_tab {
            self.state.set_side_reasoning(tab_id, level);
            cx.notify();
            return;
        }
        if self.state.streaming {
            return;
        }
        let wire_effort = level.map(|lvl| lvl.as_wire_str().to_string());
        if self.state.reasoning_effort == wire_effort {
            cx.notify();
            return;
        }
        self.state.snapshot_backend();
        self.state.reasoning_effort = wire_effort.clone();
        if let Some(session_id) = self.state.active_session_id.clone() {
            self.send(ClientCommand::SetSessionBackend {
                session_id,
                backend: self.state.active_backend,
                model: self.state.model.clone(),
                acp_agent: self.state.acp_agent.clone(),
                reasoning_effort: wire_effort,
            });
        } else {
            self.state.mark_draft_backend_dirty();
        }
        cx.notify();
    }

    pub(crate) fn start_project_pointer_down(
        &mut self,
        workspace_root: String,
        display_name: String,
        pointer_y: Pixels,
        project_order: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let was_collapsed = self.state.left_pane.is_project_collapsed(&workspace_root);
        let initial_idx = project_order
            .iter()
            .position(|w| {
                w.replace('\\', "/").to_lowercase()
                    == workspace_root.replace('\\', "/").to_lowercase()
            })
            .unwrap_or(0);
        self.project_drag = Some(ProjectDragState {
            workspace_root,
            display_name,
            start_y: f32::from(pointer_y),
            current_y: f32::from(pointer_y),
            active: false,
            was_collapsed,
            target_index: initial_idx,
            project_order,
        });
        cx.notify();
    }

    pub(crate) fn update_project_drag(&mut self, pointer_y: Pixels, cx: &mut Context<Self>) {
        let y = f32::from(pointer_y);
        let Some(drag) = self.project_drag.as_mut() else {
            return;
        };
        drag.current_y = y;
        if !drag.active && (y - drag.start_y).abs() > 5.0 {
            drag.active = true;
            // Smoothly retract chats inside the project while dragging.
            let key = drag.workspace_root.replace('\\', "/").to_lowercase();
            self.state.left_pane.collapsed_projects.insert(key);
            self.state.left_pane.close_project_menu();
            self.state.left_pane.close_thread_menu();
        }
        if drag.active {
            let bounds = self.project_header_bounds.borrow();
            if !bounds.is_empty() {
                let mut target = bounds.len().saturating_sub(1);
                for (idx, (_, _x, top, _w, height)) in bounds.iter().enumerate() {
                    let mid = top + height * 0.5;
                    if y < mid {
                        target = idx;
                        break;
                    }
                }
                drag.target_index = target;
            }
        }
        cx.notify();
    }

    pub(crate) fn finish_project_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.project_drag.take() else {
            return;
        };
        if drag.active {
            self.state.left_pane.reorder_project(
                &drag.project_order,
                &drag.workspace_root,
                drag.target_index,
            );
            // Smoothly re-expand the project if it was expanded before dragging.
            if !drag.was_collapsed {
                let key = drag.workspace_root.replace('\\', "/").to_lowercase();
                self.state.left_pane.collapsed_projects.remove(&key);
            }
        } else {
            // Short click without dragging: toggle expand/collapse smoothly.
            self.state
                .left_pane
                .toggle_project_collapsed(&drag.workspace_root);
        }
        cx.notify();
    }

    pub(crate) fn update_opacity_drag(&mut self, pointer_x: Pixels, cx: &mut Context<Self>) {
        let Some(bounds) = *self.opacity_slider_bounds.borrow() else {
            return;
        };
        let frac = slider_fraction_from_x(
            f32::from(pointer_x),
            f32::from(bounds.origin.x),
            f32::from(bounds.size.width),
            7.0,
        );
        let pct = (35.0 + frac * 65.0).round().clamp(35.0, 100.0) as u8;
        if self.state.appearance.window_opacity != pct {
            self.state.appearance.window_opacity = pct;
            cx.notify();
        }
    }

    pub(crate) fn finish_opacity_drag(&mut self, cx: &mut Context<Self>) {
        if !self.opacity_dragging {
            return;
        }
        self.opacity_dragging = false;
        let pct = self.state.appearance.window_opacity.clamp(35, 100);
        self.set_config_value("appearance", "window_opacity", &pct.to_string(), cx);
    }

    pub(crate) fn update_reasoning_drag(&mut self, pointer_x: Pixels, cx: &mut Context<Self>) {
        if self.picker_locked() {
            self.reasoning_dragging = false;
            self.reasoning_drag_fraction = None;
            self.reasoning_drag_preview_level = None;
            return;
        }
        let spec = self.picker_spec();
        if spec.supported_reasoning.len() < 2 {
            return;
        }
        let Some(bounds) = *self.reasoning_slider_bounds.borrow() else {
            return;
        };
        let frac = slider_fraction_from_x(
            f32::from(pointer_x),
            f32::from(bounds.origin.x),
            f32::from(bounds.size.width),
            8.0,
        );
        let idx = nearest_stop_index(frac, spec.supported_reasoning.len());
        self.reasoning_drag_fraction = Some(frac);
        self.reasoning_drag_preview_level = spec.supported_reasoning.get(idx).copied();
        self.reasoning_thumb_fraction = frac;
        cx.notify();
    }

    pub(crate) fn finish_reasoning_drag(&mut self, cx: &mut Context<Self>) {
        if !self.reasoning_dragging {
            return;
        }
        self.reasoning_dragging = false;
        let preview = self.reasoning_drag_preview_level.take();
        self.reasoning_drag_fraction = None;
        if let Some(level) = preview {
            self.commit_reasoning_level(Some(level), cx);
        } else {
            cx.notify();
        }
    }

    fn handle_slash_command(&mut self, content: &str, session_id: &str) -> bool {
        let mut parts = content.split_whitespace();
        let Some(cmd) = parts.next() else {
            return false;
        };
        match cmd {
            "/compact" => {
                self.send(ClientCommand::CompactSession {
                    session_id: session_id.to_string(),
                });
                true
            }
            "/rewind" => {
                self.send(ClientCommand::ListCheckpoints {
                    session_id: session_id.to_string(),
                });
                true
            }
            "/worktree" => {
                self.state.set_checkout_mode(CheckoutMode::Worktree);
                if self.state.active_worktree_id.is_none() && !self.state.worktree_pending {
                    self.state.worktree_pending = true;
                    self.send(ClientCommand::CreateWorktree {
                        session_id: session_id.to_string(),
                        label: None,
                        base: None,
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
                    self.send(ClientCommand::SetAutonomyMode {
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

    /// Returns the normalized non-empty selected byte range in `composer_text`.
    pub(crate) fn composer_selected_range(&self) -> Option<Range<usize>> {
        selected_range(&self.state.composer_text, self.state.composer_selection)
    }

    /// Maps a window pixel point into a valid UTF-8 byte offset in `composer_text`.
    pub(crate) fn composer_index_for_position(&self, pos: Point<Pixels>) -> usize {
        let len = self.state.composer_text.len();
        if len == 0 {
            return 0;
        }
        let raw = self
            .composer_layout
            .borrow()
            .as_ref()
            .map(|layout| match layout.index_for_position(pos) {
                Ok(ix) | Err(ix) => ix,
            })
            .unwrap_or(len);
        clamp_char_boundary(&self.state.composer_text, raw)
    }

    /// Replaces any selected range in `composer_text` with `replacement`,
    /// collapsing the caret to the end of `replacement`.
    /// Returns `true` if a non-empty selection was replaced.
    fn replace_composer_selection(&mut self, replacement: &str) -> bool {
        if self.composer_selected_range().is_none() {
            return false;
        }
        insert_at_selection(
            &mut self.state.composer_text,
            &mut self.state.composer_selection,
            replacement,
        );
        self.composer_reveal_caret = true;
        if self.state.composer_text.is_empty() {
            self.composer_scroll.set_offset(point(px(0.0), px(0.0)));
        }
        self.schedule_mention_refresh();
        true
    }

    /// Inserts text at the active composer caret or replaces the active selection.
    fn insert_composer_text(&mut self, inserted: &str) {
        insert_at_selection(
            &mut self.state.composer_text,
            &mut self.state.composer_selection,
            inserted,
        );
        self.composer_reveal_caret = true;
        self.schedule_mention_refresh();
    }

    fn backspace_composer(&mut self) {
        backspace_at_selection(
            &mut self.state.composer_text,
            &mut self.state.composer_selection,
        );
        self.composer_reveal_caret = true;
        if self.state.composer_text.is_empty() {
            self.composer_scroll.set_offset(point(px(0.0), px(0.0)));
        }
        self.schedule_mention_refresh();
    }

    fn delete_composer(&mut self) {
        delete_at_selection(
            &mut self.state.composer_text,
            &mut self.state.composer_selection,
        );
        self.composer_reveal_caret = true;
        if self.state.composer_text.is_empty() {
            self.composer_scroll.set_offset(point(px(0.0), px(0.0)));
        }
        self.schedule_mention_refresh();
    }

    fn move_composer_caret(&mut self, step: CursorStep, extend: bool) {
        move_selection(
            &self.state.composer_text,
            &mut self.state.composer_selection,
            step,
            extend,
        );
        self.composer_reveal_caret = true;
    }

    pub(crate) fn open_attach_file_picker(&mut self, cx: &mut Context<Self>) {
        let target_session_id = self.state.active_session_id.clone();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach files".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |app, cx| {
                    app.state
                        .attach_files_for_session(target_session_id.as_deref(), paths);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(crate) fn open_side_attach_file_picker_for_tab(
        &mut self,
        tab_id: u64,
        cx: &mut Context<Self>,
    ) {
        let target_session_id = self.state.active_session_id.clone();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach files to side chat".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |app, cx| {
                    if app.state.active_session_id == target_session_id {
                        app.state.attach_side_files_for_tab(tab_id, paths);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub(crate) fn open_new_project_modal(&mut self, cx: &mut Context<Self>) {
        self.open_new_project_modal_in_mode(NewProjectMode::OpenExisting, cx);
    }

    pub(crate) fn open_new_project_modal_in_mode(
        &mut self,
        mode: NewProjectMode,
        cx: &mut Context<Self>,
    ) {
        self.state.palette.close();
        self.state.search_open = false;
        self.state.autonomy_menu_open = false;
        self.state.left_pane.close_thread_menu();
        self.state.left_pane.cancel_rename();
        let current_ws = self.state.workspace_root.clone();
        self.state
            .new_project_modal
            .open_for_mode(&current_ws, mode);
        cx.notify();
    }

    pub(crate) fn browse_new_project_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Select project folder".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |app, cx| {
                    app.state.new_project_modal.set_picked_folder(&dir);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(crate) fn onboarding_progress(&self) -> f32 {
        self.onboarding_progress_val
    }

    pub(crate) fn skip_onboarding(&mut self, cx: &mut Context<Self>) {
        self.state.clear_setup_secret_draft();
        if self.state.setup.manual_reopen {
            self.state.close_setup_preserving_session();
            cx.notify();
            return;
        }
        if self.state.setup.resolving {
            self.state.setup.skip_requested_while_resolving = true;
            self.state.setup.open = false;
            self.state.setup.step = SetupStep::Done;
            cx.notify();
            return;
        }
        if let Some(cmd) = self
            .state
            .build_save_setup_status_command(SetupStatus::Dismissed)
        {
            self.send(cmd);
        } else {
            self.state.setup.open = false;
            self.state.setup.step = SetupStep::Done;
        }
        cx.notify();
    }

    pub(crate) fn onboarding_back(&mut self, cx: &mut Context<Self>) {
        match self.state.setup.step {
            SetupStep::Agent => self.state.set_setup_step(SetupStep::Welcome),
            SetupStep::Project => self.state.set_setup_step(SetupStep::Agent),
            SetupStep::Welcome => {
                if self.state.setup.manual_reopen {
                    self.state.close_setup_preserving_session();
                }
            }
            SetupStep::Pending | SetupStep::Done => {}
        }
        cx.notify();
    }

    fn provider_check_failed(&mut self) {
        self.checking_providers = false;
        self.state.setup.offline_notice =
            Some("Couldn’t refresh agents. Check again to retry.".into());
    }

    fn check_agents(&mut self) {
        self.setup_check_started = Instant::now();
        self.state.setup.offline_notice = None;
        self.checking_providers = self.send(ClientCommand::CheckProviderHealth);
        if !self.checking_providers {
            self.provider_check_failed();
        }
    }

    fn retry_setup(&mut self, cx: &mut Context<Self>) {
        self.setup_check_started = Instant::now();
        self.setup_failed = !self.send(ClientCommand::GetSettings);
        self.send(ClientCommand::ListSessions);
        cx.notify();
    }

    pub(crate) fn onboarding_continue(&mut self, cx: &mut Context<Self>) {
        match self.state.setup.step {
            SetupStep::Welcome => {
                self.state.set_setup_step(SetupStep::Agent);
                if self.state.setup.agent_mode == SetupAgentMode::ApiKey {
                    self.state
                        .settings
                        .begin_api_key_entry(self.state.setup.selected_provider);
                    self.state.setup.focus = SetupFocus::ApiKey;
                }
                self.check_agents();
            }
            SetupStep::Agent => {
                if !self.state.setup_continue_enabled() {
                    cx.notify();
                    return;
                }
                if self.state.setup.save_as_default {
                    if let Some(cmd) = self.state.build_save_setup_default_command() {
                        self.state.setup.pending_advance_to_project = true;
                        self.send(cmd);
                    }
                } else {
                    self.state.active_backend = match self.state.setup.agent_mode {
                        SetupAgentMode::Cli => self.state.setup.selected_backend,
                        SetupAgentMode::ApiKey => BackendKind::Native,
                    };
                    self.state.acp_agent = if self.state.active_backend == BackendKind::Acp {
                        self.state.setup.selected_acp_agent.clone()
                    } else {
                        None
                    };
                    self.state.model = self.state.setup.selected_model.clone();
                    self.state.set_setup_step(SetupStep::Project);
                }
            }
            SetupStep::Project => {
                self.submit_new_project(cx);
                return;
            }
            SetupStep::Pending | SetupStep::Done => {}
        }
        cx.notify();
    }

    fn handle_onboarding_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let key = ks.key.as_str();
        let primary_mod = ks.modifiers.control || ks.modifiers.platform;

        if self.state.disconnected.is_some() {
            if key == "enter" {
                self.reconnect_daemon(cx);
            }
            return;
        }
        if self.state.setup.resolving {
            if key == "enter" && self.setup_failed {
                self.retry_setup(cx);
            } else if key == "escape" {
                self.skip_onboarding(cx);
            }
            return;
        }
        if self.state.setup.step == SetupStep::Pending {
            return;
        }
        match self.state.setup.step {
            SetupStep::Welcome => {
                if event.is_held {
                    return;
                }
                let playing = matches!(self.intro, onboarding::Intro::Playing(..));
                self.intro = onboarding::Intro::Done;
                match key {
                    "escape" if !playing => self.skip_onboarding(cx),
                    "enter" | "space" if self.state.setup.focus == SetupFocus::Skip => {
                        self.skip_onboarding(cx)
                    }
                    "enter" | "space" => self.onboarding_continue(cx),
                    "tab" | "up" | "down" => {
                        let setup = &mut self.state.setup;
                        let i = if setup.focus == SetupFocus::Skip {
                            2
                        } else {
                            usize::from(setup.agent_mode == SetupAgentMode::ApiKey)
                        };
                        let next = (i + if key == "up" || ks.modifiers.shift {
                            2
                        } else {
                            1
                        }) % 3;
                        setup.focus = if next == 2 {
                            SetupFocus::Skip
                        } else {
                            SetupFocus::Primary
                        };
                        setup.agent_mode = if next == 1 {
                            SetupAgentMode::ApiKey
                        } else {
                            SetupAgentMode::Cli
                        };
                    }
                    _ => {}
                }
                cx.notify();
            }
            SetupStep::Agent => {
                if key == "escape" {
                    if self.state.provider_login.dismiss_sign_out_confirmation() {
                        cx.notify();
                    } else if self
                        .state
                        .settings
                        .masked_api_key()
                        .is_some_and(|m| !m.is_empty())
                    {
                        self.state.clear_setup_secret_draft();
                        cx.notify();
                    } else {
                        self.onboarding_back(cx);
                    }
                    return;
                }
                if self.state.setup.agent_mode == SetupAgentMode::ApiKey
                    && self.state.setup.focus == SetupFocus::ApiKey
                {
                    if key == "backspace" {
                        self.state.settings.edit_api_key(|k| {
                            k.pop();
                        });
                        self.state.setup.api_key_error = None;
                        cx.notify();
                        return;
                    }
                    if key.eq_ignore_ascii_case("v") && primary_mod {
                        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                            let clean: String =
                                text.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
                            if self.state.settings.api_key_entry.is_none() {
                                self.state
                                    .settings
                                    .begin_api_key_entry(self.state.setup.selected_provider);
                            }
                            self.state.settings.edit_api_key(|k| k.push_str(&clean));
                            self.state.setup.api_key_error = None;
                            cx.notify();
                        }
                        return;
                    }
                    if key == "enter" && !event.is_held {
                        if self
                            .state
                            .settings
                            .masked_api_key()
                            .is_some_and(|m| !m.is_empty())
                        {
                            self.submit_api_key(cx);
                        } else {
                            self.onboarding_continue(cx);
                        }
                        return;
                    }
                    if !primary_mod
                        && !ks.modifiers.alt
                        && let Some(ch) = ks.key_char.as_deref()
                        && !ch.is_empty()
                        && !ch.chars().all(char::is_control)
                    {
                        if self.state.settings.api_key_entry.is_none() {
                            self.state
                                .settings
                                .begin_api_key_entry(self.state.setup.selected_provider);
                        }
                        self.state.settings.edit_api_key(|k| k.push_str(ch));
                        self.state.setup.api_key_error = None;
                        cx.notify();
                        return;
                    }
                }
                if key == "enter" && !event.is_held {
                    self.onboarding_continue(cx);
                }
            }
            SetupStep::Project => {
                if key == "escape" {
                    self.onboarding_back(cx);
                } else if key == "enter" && !event.is_held {
                    self.onboarding_continue(cx);
                } else if key == "tab" {
                    let next_focus = match self.state.new_project_modal.focus {
                        NewProjectField::Name => NewProjectField::Folder,
                        NewProjectField::Folder => NewProjectField::Name,
                    };
                    self.state.new_project_modal.set_focus(next_focus);
                    cx.notify();
                } else if key == "left" {
                    self.state.new_project_modal.move_left();
                    cx.notify();
                } else if key == "right" {
                    self.state.new_project_modal.move_right();
                    cx.notify();
                } else if key == "home" {
                    self.state.new_project_modal.move_home();
                    cx.notify();
                } else if key == "end" {
                    self.state.new_project_modal.move_end();
                    cx.notify();
                } else if key == "delete" {
                    self.state.new_project_modal.delete();
                    cx.notify();
                } else if key == "backspace" {
                    self.state.new_project_modal.backspace();
                    cx.notify();
                } else if key.eq_ignore_ascii_case("v") && primary_mod {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        let clean: String =
                            text.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
                        self.state.new_project_modal.insert_str(&clean);
                        cx.notify();
                    }
                } else if !primary_mod
                    && !ks.modifiers.alt
                    && let Some(ch) = ks.key_char.as_deref()
                    && !ch.is_empty()
                    && !ch.chars().all(char::is_control)
                {
                    self.state.new_project_modal.insert_str(ch);
                    cx.notify();
                }
            }
            SetupStep::Pending | SetupStep::Done => {}
        }
    }

    pub(crate) fn submit_new_project(&mut self, cx: &mut Context<Self>) {
        let in_onboarding = self.state.setup.open;
        if in_onboarding && self.state.setup.step == SetupStep::Pending {
            // Freeze confirmation while a workspace open/create request is in flight.
            return;
        }
        let mode = self.state.new_project_modal.mode;
        let name = self.state.new_project_modal.name.trim().to_string();
        let folder = self.state.new_project_modal.folder.trim().to_string();
        let init_git = self.state.new_project_modal.init_git;

        if folder.is_empty() {
            self.state.new_project_modal.error =
                Some("Please select or enter a folder path.".into());
            cx.notify();
            return;
        }

        let reused_created_dir = in_onboarding
            .then(|| self.state.setup.created_project_dir.clone())
            .flatten()
            .filter(|dir| std::path::Path::new(dir).is_dir());

        let target = if let Some(existing) = reused_created_dir {
            std::path::PathBuf::from(existing)
        } else {
            match mode {
                NewProjectMode::OpenExisting => {
                    let Some(path) = self.state.new_project_modal.target_path() else {
                        self.state.new_project_modal.error =
                            Some("Please select or enter a folder path.".into());
                        cx.notify();
                        return;
                    };
                    if !path.is_dir() {
                        self.state.new_project_modal.error = Some(
                            "That folder does not exist. Choose an existing folder or switch to Create New."
                                .into(),
                        );
                        cx.notify();
                        return;
                    }
                    if let Err(reason) = zeal_core::check_default_workspace(
                        &path,
                        Some(&self.reconnect_paths.state_dir),
                    ) {
                        self.state.new_project_modal.error = Some(reason.explanation().to_string());
                        cx.notify();
                        return;
                    }
                    path
                }
                NewProjectMode::CreateNew => {
                    if name.is_empty() {
                        self.state.new_project_modal.error =
                            Some("Please enter a name for the new project.".into());
                        cx.notify();
                        return;
                    }
                    if name.contains('/') || name.contains('\\') || name == "." || name == ".." {
                        self.state.new_project_modal.error =
                            Some("Project name cannot contain path separators.".into());
                        cx.notify();
                        return;
                    }
                    let Some(path) = self.state.new_project_modal.target_path() else {
                        self.state.new_project_modal.error =
                            Some("Please select or enter a folder path.".into());
                        cx.notify();
                        return;
                    };
                    if let Err(reason) = zeal_core::check_default_workspace(
                        &path,
                        Some(&self.reconnect_paths.state_dir),
                    ) {
                        self.state.new_project_modal.error = Some(reason.explanation().to_string());
                        cx.notify();
                        return;
                    }
                    if let Err(err) = std::fs::create_dir_all(&path) {
                        self.state.new_project_modal.error =
                            Some(format!("Could not create folder: {err}"));
                        cx.notify();
                        return;
                    }
                    if init_git && !path.join(".git").exists() {
                        let _ = std::process::Command::new("git")
                            .arg("init")
                            .current_dir(&path)
                            .output();
                    }
                    if in_onboarding {
                        self.state.setup.created_project_dir =
                            Some(path.to_string_lossy().into_owned());
                    }
                    path
                }
            }
        };

        let resolved = std::fs::canonicalize(&target).unwrap_or(target);
        let raw_root = resolved.to_string_lossy().into_owned();
        let workspace_root = crate::state::strip_windows_verbatim_prefix(&raw_root);

        if in_onboarding {
            self.state.setup.created_project_dir = Some(workspace_root.clone());
            self.state
                .setup
                .begin_session_request(workspace_root.clone());
            // Default new users to Supervised while respecting explicit launch mode.
            self.state.autonomy_mode = self.launch_mode.unwrap_or(AutonomyMode::Supervised);
            self.state.active_backend = match self.state.setup.agent_mode {
                SetupAgentMode::Cli => self.state.setup.selected_backend,
                SetupAgentMode::ApiKey => BackendKind::Native,
            };
            self.state.acp_agent = if self.state.active_backend == BackendKind::Acp {
                self.state.setup.selected_acp_agent.clone()
            } else {
                None
            };
            self.state.model = self.state.setup.selected_model.clone();
        } else {
            self.state.new_project_modal.close();
        }

        self.state.awaiting_initial_workspace = false;
        self.state.workspace_root = workspace_root.clone();
        self.state.workspace_info = None;
        self.send(ClientCommand::GetWorkspaceInfo {
            workspace_root: workspace_root.clone(),
        });

        let title = if !name.is_empty() && mode == NewProjectMode::OpenExisting {
            Some(name)
        } else {
            None
        };
        let backend = Some(self.state.active_backend);
        let model = self.state.model.clone();
        let autonomy_mode = Some(self.state.autonomy_mode);
        let acp_agent = self.state.acp_agent.clone();
        let reasoning_effort = self.state.reasoning_effort.clone();
        self.state.begin_new_session();
        if self.send(ClientCommand::CreateSession {
            account: None,
            workspace_root,
            title,
            backend,
            model,
            autonomy_mode,
            acp_agent,
            reasoning_effort,
        }) {
            self.send(ClientCommand::ListSessions);
        } else if in_onboarding {
            self.state.setup.active_request_id = None;
            self.state.setup.pending_project_root = None;
            self.state.setup.session_create_error =
                Some("Not connected to Zeal daemon. Retry when connected.".to_string());
            self.state.setup.step = SetupStep::Project;
            self.state.awaiting_session_create = false;
        }
        cx.notify();
    }

    pub(crate) fn side_composer_dock_progress(&self, tab_id: u64) -> f32 {
        self.side_composer_dock_progress
            .get(&tab_id)
            .copied()
            .unwrap_or_else(|| {
                if self
                    .state
                    .right_pane
                    .side(tab_id)
                    .is_some_and(|s| !s.entries.is_empty())
                {
                    1.0
                } else {
                    0.0
                }
            })
    }

    pub(crate) fn submit_composer(&mut self, cx: &mut Context<Self>) {
        if !self.state.has_workspace() {
            self.open_new_project_modal(cx);
            return;
        }
        if !self.state.can_submit_composer() {
            return;
        }
        let raw_content = self.state.composer_text.trim().to_string();
        let Some(session_id) = self.state.active_session_id.clone() else {
            return;
        };
        if self.state.attached_files.is_empty()
            && raw_content.starts_with('/')
            && self.handle_slash_command(&raw_content, &session_id)
        {
            self.state.clear_composer();
            self.composer_selecting = false;
            self.pending_mention_query = None;
            cx.notify();
            return;
        }
        let content = format_prompt_with_attachments(
            &raw_content,
            &self.state.attached_files,
            &self.state.workspace_root,
        );
        if self.state.checkout_mode == CheckoutMode::Worktree
            && self.state.active_worktree_id.is_none()
        {
            if self.state.worktree_pending {
                self.state.status_message =
                    Some("Worktree creation already in progress; prompt not sent yet.".to_string());
                cx.notify();
                return;
            }
            let pending = crate::state::PendingWorktreePrompt {
                session_id: session_id.clone(),
                content,
                raw_input: raw_content,
                attached_files: self.state.attached_files.clone(),
            };
            self.state.queue_worktree_prompt(pending);
            if !self.send(ClientCommand::CreateWorktree {
                session_id,
                label: None,
                base: None,
            }) {
                self.state.worktree_pending = false;
                self.state.pending_worktree_prompt = None;
                cx.notify();
                return;
            }
            self.state.clear_composer();
            self.composer_selecting = false;
            self.pending_mention_query = None;
            cx.notify();
            return;
        }
        if !self.send(ClientCommand::SendPrompt {
            session_id: session_id.clone(),
            content: content.clone(),
        }) {
            // The text and attachments stay, so that they can be sent again.
            cx.notify();
            return;
        }
        self.state
            .track_submission(session_id, content, raw_content);
        self.state.clear_composer();
        self.composer_selecting = false;
        self.pending_mention_query = None;
        cx.notify();
    }

    pub(crate) fn send_commands(&mut self, commands: Vec<ClientCommand>) -> bool {
        commands.into_iter().all(|command| self.send(command))
    }

    pub(crate) fn open_connections_hub(&mut self, origin: HubOrigin, cx: &mut Context<Self>) {
        let cmds = self.state.open_connections_hub(origin);
        if !cmds.is_empty() && !self.send_commands(cmds) {
            self.state.connections.apply_send_failure();
        }
        cx.notify();
    }

    pub(crate) fn open_connections_confirmation(
        &mut self,
        origin: HubOrigin,
        key: ConnectionKey,
        confirmation: HubConfirmation,
        cx: &mut Context<Self>,
    ) {
        let cmds = self
            .state
            .open_connections_confirmation(origin, key, confirmation);
        if !cmds.is_empty() && !self.send_commands(cmds) {
            self.state.connections.apply_send_failure();
        }
        cx.notify();
    }

    pub(crate) fn close_connections_hub(&mut self, cx: &mut Context<Self>) {
        self.state.close_connections_hub();
        cx.notify();
    }

    pub(crate) fn refresh_connections_hub(&mut self, cx: &mut Context<Self>) {
        let cmd = self
            .state
            .connections
            .request_refresh(self.state.active_session_id.clone());
        if !self.send(cmd) {
            self.state.connections.apply_send_failure();
        }
        cx.notify();
    }

    pub(crate) fn retry_connections_refresh(&mut self, cx: &mut Context<Self>) {
        let cmd = self
            .state
            .connections
            .retry_refresh(self.state.active_session_id.clone());
        if !self.send(cmd) {
            self.state.connections.apply_send_failure();
        }
        cx.notify();
    }

    pub(crate) fn recheck_connection_setup(&mut self, key: ConnectionKey, cx: &mut Context<Self>) {
        if let Some(cmd) = self.state.connections.request_setup_check(key)
            && !self.send(cmd)
        {
            self.state.connections.apply_send_failure();
        }
        cx.notify();
    }

    pub(crate) fn submit_connection_mutation(
        &mut self,
        key: ConnectionKey,
        action: ConnectionMutation,
        cx: &mut Context<Self>,
    ) {
        let dirty = self.state.settings.raw_editor_dirty;
        if let Some(cmd) = self.state.connections.request_mutation(key, action, dirty)
            && !self.send(cmd)
        {
            self.state.connections.apply_send_failure();
        }
        cx.notify();
    }

    pub(crate) fn discard_settings_and_run_connection_mutation(
        &mut self,
        key: ConnectionKey,
        action: ConnectionMutation,
        cx: &mut Context<Self>,
    ) {
        self.state.settings.reload_raw_editor();
        if let Some(cmd) = self.state.connections.request_mutation(key, action, false)
            && !self.send(cmd)
        {
            self.state.connections.apply_send_failure();
        }
        cx.notify();
    }

    pub(crate) fn go_to_raw_config_from_hub(&mut self, cx: &mut Context<Self>) {
        self.state.connections.close();
        let section = self.state.settings.section;
        self.side_model_menu_tab = None;
        self.settings_jump = None;
        let cmds = self.state.open_settings(section);
        self.state.settings.open_raw_editor();
        self.send_commands(cmds);
        cx.notify();
    }

    pub(crate) fn inspect_workspace_trust_from_hub(&mut self, cx: &mut Context<Self>) {
        self.state.connections.close();
        let cmds = self.state.open_settings(SettingsSection::Permissions);
        self.send_commands(cmds);
        cx.notify();
    }

    fn handle_connections_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let key = ks.key.as_str();
        let shift = ks.modifiers.shift;
        let primary_mod = ks.modifiers.control || ks.modifiers.platform;

        if key == "escape" {
            self.state.handle_connections_escape();
            cx.notify();
            return;
        }
        if self.state.connections.confirmation.is_some() {
            // Keep confirmation focus trapped; require explicit click or Escape so
            // stray Enter keys cannot trigger destructive removals.
            return;
        }
        if key == "tab" {
            if !self.state.connections.detail_open {
                self.state.connections.focus = match (self.state.connections.focus, shift) {
                    (HubFocus::Search, _) => HubFocus::List,
                    (HubFocus::List, _) => HubFocus::Search,
                    _ => HubFocus::Search,
                };
                if self.state.connections.focus == HubFocus::List
                    && self.state.connections.selected_key.is_none()
                {
                    self.state.connections.select_next();
                }
            }
            cx.notify();
            return;
        }
        if self.state.connections.detail_open {
            return;
        }
        match key {
            "down" => {
                self.state.connections.focus = HubFocus::List;
                self.state.connections.select_next();
                cx.notify();
            }
            "up" => {
                self.state.connections.focus = HubFocus::List;
                self.state.connections.select_prev();
                cx.notify();
            }
            "enter" if !event.is_held => {
                let target_key = self
                    .state
                    .connections
                    .selected_key
                    .clone()
                    .filter(|k| self.state.connections.visible_keys().contains(k))
                    .or_else(|| self.state.connections.visible_keys().into_iter().next());
                if let Some(target_key) = target_key {
                    self.state.connections.open_detail(target_key);
                    cx.notify();
                }
            }
            "backspace" if self.state.connections.focus == HubFocus::Search => {
                let mut q = self.state.connections.query.clone();
                q.pop();
                self.state.connections.set_query(q);
                cx.notify();
            }
            _ if key.eq_ignore_ascii_case("v")
                && primary_mod
                && self.state.connections.focus == HubFocus::Search =>
            {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    let clean: String =
                        text.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
                    let mut q = self.state.connections.query.clone();
                    q.push_str(&clean);
                    self.state.connections.set_query(q);
                    cx.notify();
                }
            }
            _ if !primary_mod
                && !ks.modifiers.alt
                && self.state.connections.focus == HubFocus::Search =>
            {
                if let Some(ch) = ks.key_char.as_deref()
                    && !ch.is_empty()
                    && !ch.chars().all(char::is_control)
                {
                    let mut q = self.state.connections.query.clone();
                    q.push_str(ch);
                    self.state.connections.set_query(q);
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    fn page_scroll(&self) -> &ScrollHandle {
        let settings = &self.state.settings;
        &self.settings_scroll[&(!settings.raw_editor_open).then_some(settings.section)]
    }

    fn open_settings_raw(&mut self) {
        self.dismiss_settings_menus();
        self.state.settings.section_search.clear();
        self.state.settings.search_index = 0;
        self.state.settings.open_raw_editor();
    }

    fn navigate_settings(
        &mut self,
        page: SettingsSection,
        target: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        self.select_settings_section(page, cx);
        self.settings_jump = target;
    }

    fn dismiss_settings_menus(&mut self) -> bool {
        let picker = self.settings_menu.take().is_some();
        let account = self.provider_account_menu.take().is_some();
        picker || account
    }

    pub(crate) fn open_settings(&mut self, section: SettingsSection, cx: &mut Context<Self>) {
        self.side_model_menu_tab = None;
        let cmds = self.state.open_settings(section);
        self.send_commands(cmds);
        cx.notify();
    }

    pub(crate) fn select_settings_section(
        &mut self,
        section: SettingsSection,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_settings_menus();
        self.settings_target = None;
        let cmds = self.state.select_settings_section(section);
        self.send_commands(cmds);
        cx.notify();
    }

    pub(crate) fn toggle_settings(&mut self, cx: &mut Context<Self>) {
        if self.state.settings.open {
            self.request_close_settings(cx);
        } else {
            let section = self.state.settings.section;
            self.open_settings(section, cx);
        }
    }

    fn capture_closing_settings(&mut self) {
        self.closing_settings = Some(ClosingSettingsSnapshot {
            raw_editor_open: self.state.settings.raw_editor_open,
            feedback_message: self.state.settings.feedback_message.clone(),
            feedback_is_error: self.state.settings.feedback_is_error,
        });
    }

    pub(crate) fn try_close_settings(&mut self) -> bool {
        self.dismiss_settings_menus();
        let was_open = self.state.settings.open;
        if was_open {
            self.capture_closing_settings();
        }
        if !self.state.request_close_settings() {
            self.closing_settings = None;
            return false;
        }
        if was_open {
            self.state.focus_composer();
            self.pending_settings_focus_restore = true;
        }
        true
    }

    fn sync_settings_fade(&mut self, now: Instant, reduced_motion: bool) {
        let open = self.state.settings.open;
        let (target, duration) = if open {
            self.pending_settings_focus_restore = false;
            self.closing_settings = None;
            (1.0, POPUP_ENTER_DURATION)
        } else {
            (0.0, SETTINGS_EXIT_DURATION)
        };
        self.settings_fade
            .set_target_with_duration_at(target, duration, now, reduced_motion);
        self.settings_fade.settle_if_done(now);
        if !open && !self.settings_fade.is_animating(now) {
            self.closing_settings = None;
        }
    }

    pub(crate) fn request_close_settings(&mut self, cx: &mut Context<Self>) {
        let _ = self.try_close_settings();
        cx.notify();
    }

    pub(crate) fn set_config_value(
        &mut self,
        table: &str,
        key: &str,
        value_literal: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(cmd) =
            self.state
                .settings
                .build_set_config_value_command(table, key, value_literal)
            && !self.send(cmd)
        {
            self.state.settings.saving_config = false;
            self.state
                .settings
                .show_error("Could not save. Reconnect and try again.");
        }
        cx.notify();
    }

    pub(crate) fn remove_config_key(&mut self, table: &str, key: &str, cx: &mut Context<Self>) {
        if let Some(cmd) = self
            .state
            .settings
            .build_remove_config_key_command(table, key)
            && !self.send(cmd)
        {
            self.state.settings.saving_config = false;
        }
        cx.notify();
    }

    /// Asks for a folder, and saves it as the place for new worktrees.
    pub(crate) fn choose_worktree_root(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose worktree folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |app, cx| {
                if let Some(cmd) = app
                    .state
                    .settings
                    .build_set_worktree_root_command(&path.to_string_lossy())
                    && !app.send(cmd)
                {
                    app.state.settings.saving_config = false;
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn add_allowlist_host(&mut self, cx: &mut Context<Self>) {
        if let Some(cmd) = self.state.settings.build_add_host_command()
            && !self.send(cmd)
        {
            self.state.settings.saving_config = false;
        }
        cx.notify();
    }

    pub(crate) fn remove_allowlist_host(&mut self, host: &str, cx: &mut Context<Self>) {
        if let Some(cmd) = self.state.settings.build_remove_host_command(host)
            && !self.send(cmd)
        {
            self.state.settings.saving_config = false;
        }
        cx.notify();
    }

    pub(crate) fn apply_accent_input(&mut self, cx: &mut Context<Self>) {
        let raw = self.state.settings.accent_input.trim().to_string();
        if !raw.is_empty() && parse_hex_rgb(&raw).is_none() {
            self.state.settings.feedback_message =
                Some("Accent color must be empty or #rrggbb.".to_string());
            self.state.settings.feedback_is_error = true;
            cx.notify();
            return;
        }
        let lit = format!("\"{raw}\"");
        self.set_config_value("appearance", "accent_color", &lit, cx);
    }

    pub(crate) fn apply_default_model_input(&mut self, cx: &mut Context<Self>) {
        let raw = self.state.settings.default_model_input.trim().to_string();
        if raw.is_empty() {
            self.state.settings.feedback_message =
                Some("Default model cannot be empty.".to_string());
            self.state.settings.feedback_is_error = true;
            cx.notify();
            return;
        }
        let escaped = raw.replace('\\', "\\\\").replace('"', "\\\"");
        let lit = format!("\"{escaped}\"");
        self.set_config_value("llm", "default_model", &lit, cx);
    }

    pub(crate) fn submit_api_key(&mut self, cx: &mut Context<Self>) {
        if let Some(cmd) = self.state.settings.submit_api_key_entry()
            && !self.send(cmd)
        {
            self.state.settings.saving_api_key = false;
        }
        cx.notify();
    }

    pub(crate) fn submit_account_form(&mut self, cx: &mut Context<Self>) {
        if let Some(cmd) = self.state.settings.build_add_account_command()
            && !self.send(cmd)
        {
            self.state.settings.saving_config = false;
        }
        cx.notify();
    }

    pub(crate) fn save_raw_settings_editor(&mut self, cx: &mut Context<Self>) {
        if let Some(cmd) = self.state.settings.build_save_raw_editor_command()
            && !self.send(cmd)
        {
            self.state.settings.saving_config = false;
        }
        cx.notify();
    }

    /// Rows and columns that fit into a terminal cell of `area`.
    fn terminal_grid_for_area(&self, area: Size<Pixels>) -> (u16, u16) {
        let term_px = self.state.terminal_mono_px();
        let base_px = self.state.appearance.mono_px().max(1.0);
        let cell_width = (self.code_cell_width * (term_px / base_px)).max(4.0);
        compute_terminal_grid(
            f32::from(area.width) - 2.0 * TERM_PADDING_PX,
            f32::from(area.height) - 2.0 * TERM_PADDING_PX,
            cell_width,
            self.state.terminal_row_height_px(),
        )
    }

    /// Rows and columns that fit into the focused terminal tab.
    fn terminal_grid(&self) -> (u16, u16) {
        let Some(area) = self
            .state
            .right_pane
            .active_tab_id
            .and_then(|id| self.terminal_areas.get(&id).copied())
            .or_else(|| self.terminal_areas.values().next().copied())
        else {
            return DEFAULT_TERMINAL_GRID;
        };
        self.terminal_grid_for_area(area)
    }

    /// Whether terminal tab `tab_id` has another size than `area` has space for.
    pub(crate) fn terminal_needs_resize(&self, tab_id: u64, area: Size<Pixels>) -> bool {
        if self.terminal_areas.get(&tab_id).copied() != Some(area) {
            return true;
        }
        let Some(base_sid) = self.state.active_session_id.as_deref() else {
            return false;
        };
        let Some(term_key) = self.state.right_pane.terminal_key_for_tab(base_sid, tab_id) else {
            return false;
        };
        let target = self.terminal_grid_for_area(area);
        self.state
            .right_pane
            .terminal_for_session(&term_key)
            .is_some_and(|screen| screen.size() != target)
    }

    /// Fits terminal tab `tab_id` into `area`, emitting `ResizeTerminal` only when changed.
    pub(crate) fn resize_terminal(
        &mut self,
        tab_id: u64,
        area: Size<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.terminal_areas.insert(tab_id, area);
        let (rows, cols) = self.terminal_grid_for_area(area);
        let Some(base_sid) = self.state.active_session_id.clone() else {
            return;
        };
        if let Some(cmd) = self
            .state
            .right_pane
            .resize_terminal_cell(&base_sid, tab_id, rows, cols)
        {
            let _ = self.bridge.send(cmd);
            cx.notify();
        }
    }

    pub(crate) fn toggle_left_pane(&mut self, cx: &mut Context<Self>) {
        self.state.toggle_left_pane();
        if self.state.left_pane_open {
            self.send_commands(commands_for_left_pane_open(&self.state));
        }
        cx.notify();
    }

    pub(crate) fn toggle_right_pane(&mut self, cx: &mut Context<Self>) {
        self.state.toggle_right_pane();
        if self.state.right_pane.tool_chooser.open {
            self.side_model_menu_tab = None;
        }
        if self.state.right_pane_open
            && let Some(tab) = self.state.right_pane.visible_tab()
        {
            let (rows, cols) = self.terminal_grid();
            let cmds = commands_for_right_tab(&mut self.state, tab, rows, cols);
            self.send_commands(cmds);
        }
        cx.notify();
    }

    pub(crate) fn toggle_right_plus_chooser(&mut self, cx: &mut Context<Self>) {
        if self.state.right_pane.tool_chooser.open
            && self.state.right_pane.tool_chooser.anchor
                == Some(crate::right_pane::ToolChooserAnchor::RightPanePlusButton)
        {
            self.dismiss_tool_chooser(true, cx);
        } else {
            self.side_model_menu_tab = None;
            self.state
                .open_tool_chooser(crate::right_pane::ToolChooserAnchor::RightPanePlusButton);
            cx.notify();
        }
    }

    pub(crate) fn dismiss_tool_chooser(&mut self, restore_focus: bool, cx: &mut Context<Self>) {
        self.state.dismiss_tool_chooser(restore_focus);
        cx.notify();
    }

    pub(crate) fn select_tool_from_chooser(&mut self, tab: RightPaneTab, cx: &mut Context<Self>) {
        let had_tab = self
            .state
            .right_pane
            .tab_entries
            .iter()
            .any(|e| e.kind == tab);
        let anchor = self.state.select_tool_from_chooser(tab);
        let (rows, cols) = self.terminal_grid();
        let cmds = commands_for_right_tab(&mut self.state, tab, rows, cols);
        self.send_commands(cmds);
        let opened_new = anchor == Some(crate::right_pane::ToolChooserAnchor::RightPanePlusButton);
        if tab == RightPaneTab::Browser
            && (!had_tab || opened_new)
            && let Some(cmd) = self.state.fresh_browser_open_command()
        {
            self.send(cmd);
        }
        cx.notify();
    }

    pub(crate) fn toggle_activity(&mut self, cx: &mut Context<Self>) {
        if let Some(cmd) = self.state.toggle_activity() {
            self.send(cmd);
        }
        if self.state.activity.is_expanded() {
            self.state.autonomy_menu_open = false;
            if self.state.model_menu_open || self.side_model_menu_tab.is_some() {
                self.dismiss_model_picker(false);
            }
            let _ = self.state.close_message_menu();
            let _ = self.state.right_pane.close_split_menu();
            let _ = self.state.right_pane.close_tab_overflow();
        }
        if self.state.activity.is_expanded()
            && self.state.active_session_id.is_some()
            && (!self.state.pulls.is_empty() || self.state.pull_discovery_enabled)
        {
            let cmd = self.state.request_pulls(false);
            self.send(cmd);
        }
        cx.notify();
    }

    pub(crate) fn toggle_activity_pin(&mut self, cx: &mut Context<Self>) {
        self.state.toggle_activity_pin();
        cx.notify();
    }

    pub(crate) fn collapse_activity(&mut self, cx: &mut Context<Self>) {
        self.state.collapse_activity();
        cx.notify();
    }

    pub(crate) fn close_activity(&mut self, cx: &mut Context<Self>) {
        self.state.close_activity();
        cx.notify();
    }

    pub(crate) fn open_pull_review(&mut self, key: zeal_protocol::PullKey, cx: &mut Context<Self>) {
        let cmds = self.state.open_pull_review(key);
        self.send_commands(cmds);
        cx.notify();
    }

    pub(crate) fn open_prepare_pr(&mut self, cx: &mut Context<Self>) {
        let cmds = self.state.open_prepare_pr();
        self.send_commands(cmds);
        cx.notify();
    }

    pub(crate) fn open_edit_pull_draft(&mut self, cx: &mut Context<Self>) {
        if let Some(cmd) = self.state.open_edit_pull_draft() {
            self.send(cmd);
        }
        cx.notify();
    }

    pub(crate) fn rebuild_pull_draft(&mut self, cx: &mut Context<Self>) {
        if let Some(Some(cmd)) = self.state.cancel_pull_mutation() {
            self.send(cmd);
        }
        if let Some(cmd) = self.state.rebuild_pull_draft() {
            self.send(cmd);
        }
        cx.notify();
    }

    pub(crate) fn select_draft_remote(
        &mut self,
        owner: String,
        repo: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(Some(cmd)) = self.state.cancel_pull_mutation() {
            self.send(cmd);
        }
        if let Some(cmd) = self.state.select_draft_remote(owner, repo) {
            self.send(cmd);
        }
        cx.notify();
    }

    pub(crate) fn focus_draft_field(
        &mut self,
        field: crate::state::PullDraftField,
        cx: &mut Context<Self>,
    ) {
        self.state.focus_draft_field(field);
        cx.notify();
    }

    pub(crate) fn keep_editing_draft(&mut self, cx: &mut Context<Self>) {
        if self.state.keep_editing_draft() {
            cx.notify();
        }
    }

    pub(crate) fn confirm_discard_draft(&mut self, cx: &mut Context<Self>) {
        let cmds = self.state.confirm_discard_draft();
        self.send_commands(cmds);
        cx.notify();
    }

    pub(crate) fn close_pull_review(&mut self, cx: &mut Context<Self>) {
        if let Some(Some(cmd)) = self.state.cancel_pull_mutation() {
            self.send(cmd);
        }
        if let Some(key) = self
            .state
            .active_review()
            .filter(|r| r.draft_mode && !r.draft_dirty)
            .and_then(|r| r.return_to_review.clone())
        {
            self.open_pull_review(key, cx);
            return;
        }
        if self.state.close_pull_review() {
            cx.notify();
        }
    }

    pub(crate) fn prepare_draft_mutation(&mut self, cx: &mut Context<Self>) {
        if let Some(cmd) = self.state.prepare_draft_mutation() {
            self.send(cmd);
        }
        cx.notify();
    }

    pub(crate) fn prepare_merge_mutation(&mut self, cx: &mut Context<Self>) {
        if let Some(cmd) = self.state.prepare_merge_mutation() {
            self.send(cmd);
        }
        cx.notify();
    }

    pub(crate) fn set_pull_merge_method(
        &mut self,
        method: zeal_protocol::PullMergeMethod,
        cx: &mut Context<Self>,
    ) {
        if let Some(Some(cmd)) = self.state.cancel_pull_mutation() {
            self.send(cmd);
        }
        self.state.set_pull_merge_method(method);
        cx.notify();
    }

    pub(crate) fn cancel_pull_mutation(&mut self, cx: &mut Context<Self>) {
        if let Some(opt_cmd) = self.state.cancel_pull_mutation() {
            if let Some(cmd) = opt_cmd {
                self.send(cmd);
            }
            cx.notify();
        }
    }

    pub(crate) fn confirm_pull_mutation(&mut self, cx: &mut Context<Self>) {
        if let Some(cmd) = self.state.confirm_pull_mutation() {
            self.send(cmd);
        }
        cx.notify();
    }

    pub(crate) fn reconcile_pull_mutation(&mut self, cx: &mut Context<Self>) {
        if let Some(cmd) = self.state.reconcile_pull_mutation() {
            self.send(cmd);
        }
        cx.notify();
    }

    pub(crate) fn link_mutation_pull(
        &mut self,
        key: zeal_protocol::PullKey,
        source: zeal_protocol::PullSource,
        cx: &mut Context<Self>,
    ) {
        if let Some(cmd) = self.state.link_mutation_pull(key, source) {
            self.send(cmd);
        }
        cx.notify();
    }

    fn escape_pull_review(&mut self, cx: &mut Context<Self>) -> bool {
        if self.state.active_review().is_none() {
            return false;
        }
        if let Some(opt_cmd) = self.state.cancel_pull_mutation() {
            if let Some(cmd) = opt_cmd {
                self.send(cmd);
            }
            cx.notify();
            return true;
        }
        if let Some(key_back) = self
            .state
            .active_review()
            .filter(|r| {
                r.draft_mode
                    && !r.draft_dirty
                    && !r.draft.discard_confirm
                    && !r.feedback.open
                    && !r.mutation.has_active_preview()
            })
            .and_then(|r| r.return_to_review.clone())
        {
            self.open_pull_review(key_back, cx);
            return true;
        }
        if self.state.handle_pull_review_escape() {
            cx.notify();
            return true;
        }
        false
    }

    fn handle_pull_review_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let key = ks.key.as_str();
        let shift = ks.modifiers.shift;
        let primary_mod = ks.modifiers.control || ks.modifiers.platform;

        if key == "escape" {
            let _ = self.escape_pull_review(cx);
            return;
        }

        // Keyboard support for the dedicated mutation confirmation dialog (Cancel focused by default).
        if let Some(review) = self.state.active_review()
            && review.mutation.preview.is_some()
        {
            match key {
                "tab" | "left" | "right" => {
                    self.state.toggle_pull_mutation_focus();
                    cx.notify();
                }
                "enter" | "space" => {
                    if review.mutation.cancel_focused {
                        self.cancel_pull_mutation(cx);
                    } else {
                        self.confirm_pull_mutation(cx);
                    }
                }
                _ => {}
            }
            return;
        }

        let in_draft = self.state.active_review().is_some_and(|r| r.draft_mode);
        if !in_draft {
            return;
        }

        if key == "tab" {
            self.state.cycle_draft_field(shift);
            cx.notify();
            return;
        }

        if !self.state.is_draft_field_focused() {
            return;
        }

        let focused = self
            .state
            .active_review()
            .map(|r| r.draft.focused_field)
            .unwrap_or_default();
        let is_body = focused == crate::state::PullDraftField::Body;

        if primary_mod && !ks.modifiers.alt {
            if key.eq_ignore_ascii_case("v")
                && let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
            {
                let insert = if is_body {
                    text
                } else {
                    sanitize_single_line(&text)
                };
                if self
                    .state
                    .edit_draft_at_cursor(|cursor, input| cursor.insert(input, &insert))
                {
                    cx.notify();
                }
            }
            return;
        }

        let step = match key {
            "left" => Some(CursorStep::Left),
            "right" => Some(CursorStep::Right),
            "up" if is_body => Some(CursorStep::Up),
            "down" if is_body => Some(CursorStep::Down),
            "home" => Some(CursorStep::LineStart),
            "end" => Some(CursorStep::LineEnd),
            _ => None,
        };
        let edited = self
            .state
            .edit_draft_at_cursor(|cursor, input| match (key, step) {
                (_, Some(step)) => cursor.step(input, step),
                ("backspace", _) => cursor.backspace(input),
                ("delete", _) => cursor.delete(input),
                ("enter", _) if is_body => cursor.insert(input, "\n"),
                ("enter", _) => {}
                ("space", _) => cursor.insert(input, " "),
                _ => {
                    if let Some(ch) = ks.key_char.as_deref()
                        && !ch.is_empty()
                        && !ch.chars().all(char::is_control)
                    {
                        cursor.insert(input, ch);
                    }
                }
            });
        if edited {
            cx.notify();
        }
    }

    pub(crate) fn set_review_section(
        &mut self,
        section: zeal_protocol::ReviewSection,
        cx: &mut Context<Self>,
    ) {
        if let Some(cmd) = self.state.set_review_section(section) {
            self.send(cmd);
        }
        cx.notify();
    }

    pub(crate) fn refresh_pull_review(&mut self, cx: &mut Context<Self>) {
        if let Some(cmd) = self.state.refresh_pull_review() {
            self.send(cmd);
        }
        cx.notify();
    }

    pub(crate) fn review_retry(&mut self, cx: &mut Context<Self>) {
        if let Some(cmd) = self.state.review_retry() {
            self.send(cmd);
        }
        cx.notify();
    }

    pub(crate) fn load_more_review_page(&mut self, cx: &mut Context<Self>) {
        if let Some(cmd) = self.state.load_more_review_page() {
            self.send(cmd);
        }
        cx.notify();
    }

    pub(crate) fn request_job_log_excerpt(
        &mut self,
        run_id: u64,
        run_attempt: u32,
        job_id: u64,
        cx: &mut Context<Self>,
    ) {
        if let Some(cmd) = self
            .state
            .request_job_log_excerpt(run_id, run_attempt, job_id)
        {
            self.send(cmd);
        }
        cx.notify();
    }

    pub(crate) fn toggle_feedback_source(
        &mut self,
        source: zeal_protocol::FeedbackSourceId,
        cx: &mut Context<Self>,
    ) {
        self.state.toggle_feedback_source(source);
        cx.notify();
    }

    pub(crate) fn clear_feedback_selection(&mut self, cx: &mut Context<Self>) {
        self.state.clear_feedback_selection();
        cx.notify();
    }

    pub(crate) fn request_feedback_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(cmd) = self.state.request_feedback_preview() {
            self.send(cmd);
        }
        cx.notify();
    }

    pub(crate) fn cancel_feedback_preview(&mut self, cx: &mut Context<Self>) {
        if self.state.cancel_feedback_preview() {
            cx.notify();
        }
    }

    pub(crate) fn send_feedback_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(cmd) = self.state.send_feedback_preview() {
            self.send(cmd);
        }
        cx.notify();
    }

    pub(crate) fn dispatch_activity_action(
        &mut self,
        action: ActivityAction,
        cx: &mut Context<Self>,
    ) {
        let open_url = match &action {
            ActivityAction::OpenPull(url) if url.starts_with("https://github.com/") => {
                Some(url.clone())
            }
            _ => None,
        };
        if matches!(action, ActivityAction::OpenTerminal) {
            let (rows, cols) = self.terminal_grid();
            if let Some(cmd) = self.state.open_terminal_from_activity(rows, cols) {
                self.send(cmd);
            }
            cx.notify();
            return;
        }
        if let ActivityAction::ReviewPull(key) = action {
            if !self.state.activity.pinned {
                self.state.activity.open = false;
                self.state.activity.collapsed = false;
            }
            self.open_pull_review(key, cx);
            return;
        }
        let is_refresh = matches!(action, ActivityAction::Refresh);
        let prev_session = self.state.active_session_id.clone();
        if let Some(cmd) = self.state.apply_activity_action(action) {
            self.send(cmd);
        }
        if self.state.active_session_id != prev_session
            && let Some(new_sid) = self.state.active_session_id.clone()
        {
            self.load_session(&new_sid);
        }
        if is_refresh
            && self.state.active_session_id.is_some()
            && (!self.state.pulls.is_empty() || self.state.pull_discovery_enabled)
        {
            let cmd = self.state.request_pulls(true);
            self.send(cmd);
        }
        if let Some(url) = open_url {
            self.open_web_link(&url, cx);
        }
        cx.notify();
    }

    fn open_chat_link(&mut self, url: &str, cx: &mut Context<Self>) {
        if let Ok(key) = zeal_protocol::parse_pull_reference(url, None) {
            let existing = self
                .state
                .right_pane
                .pull_tabs
                .iter()
                .find(|(_, tab)| tab.key.identity_key() == key.identity_key())
                .map(|(&id, _)| id);
            if let Some(id) = existing {
                self.activate_right_tab_id(id, cx);
                self.load_pull_tab(id, zeal_protocol::PullTabSection::Summary, cx);
                return;
            }
            let id = self.state.right_pane.open_new_tab(RightPaneTab::Pull);
            let section = zeal_protocol::PullTabSection::Summary;
            self.state.right_pane.pull_tabs.insert(
                id,
                crate::right_pane::PullTab {
                    key,
                    section,
                    expanded_file: None,
                    request_id: 0,
                    summary: None,
                    page: None,
                },
            );
            self.activate_right_tab_id(id, cx);
            self.load_pull_tab(id, section, cx);
        } else if crate::markdown::file_reference(url).is_some() {
            if let Some(cmd) = self.state.chat_file_request(url) {
                self.send(cmd);
            } else {
                self.state.status_message = Some("File is outside this checkout.".into());
            }
            cx.notify();
        } else {
            self.open_web_link(url, cx);
        }
    }

    fn load_pull_tab(
        &mut self,
        id: u64,
        section: zeal_protocol::PullTabSection,
        cx: &mut Context<Self>,
    ) {
        if let Some(cmd) = self.state.request_pull_tab(id, section) {
            self.send(cmd);
        }
        cx.notify();
    }

    /// Opens a web link where the settings say.
    pub(crate) fn open_web_link(&mut self, url: &str, cx: &mut Context<Self>) {
        match self.state.web_link_action(url) {
            WebLinkAction::System(url) => cx.open_url(&url),
            WebLinkAction::Embedded(command) => {
                let _ = self.state.dismiss_tool_chooser(false);
                self.state.right_pane_open = true;
                self.state.saved_panes_before_focus = None;
                // Not `select_right_tab`: the start page must not load in front of the link.
                self.state.right_pane.open_tab(RightPaneTab::Browser);
                self.state.prepare_embedded_link(&command);
                self.after_right_tab_activated(RightPaneTab::Browser, cx);
                self.send(command);
            }
            WebLinkAction::Refused(reason) => {
                self.state.status_message = Some(reason.to_string());
            }
        }
        cx.notify();
    }

    pub(crate) fn copy_link(&mut self, url: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(url));
        self.state.status_message = Some("Copied link".to_string());
        cx.notify();
    }

    /// Copies a code block's body and shows "Copied" on its button for a moment.
    pub(crate) fn copy_code(&mut self, block: chat::LinkRef, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(block.url.clone()));
        self.copied_code = Some(block.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(1600))
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.copied_code.as_ref() == Some(&block) {
                    app.copied_code = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn select_right_tab(&mut self, tab: RightPaneTab, cx: &mut Context<Self>) {
        let had_tab = self
            .state
            .right_pane
            .tab_entries
            .iter()
            .any(|e| e.kind == tab);
        let _ = self.state.dismiss_tool_chooser(false);
        self.state.right_pane_open = true;
        self.state.saved_panes_before_focus = None;
        self.state.right_pane.open_tab(tab);
        self.after_right_tab_activated(tab, cx);
        if tab == RightPaneTab::Browser
            && !had_tab
            && let Some(cmd) = self.state.fresh_browser_open_command()
        {
            self.send(cmd);
        }
    }

    pub(crate) fn open_changes_review(
        &mut self,
        target_path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.select_right_tab(RightPaneTab::Diffs, cx);
        if let Some(tab_id) = self.state.right_pane.active_diffs_tab_id()
            && let Some(diffs) = self.state.right_pane.diffs_mut(tab_id)
        {
            diffs.branch.choose_mode(false);
            if let Some(ref path) = target_path {
                diffs.focus_change_path(path);
            }
        }
        if let Some(path) = target_path
            && self.state.active_session_id.is_some()
        {
            let cmd = self.state.request_changes(Some(path));
            self.send(cmd);
        }
        cx.notify();
    }

    pub(crate) fn open_checkpoint_in_history(
        &mut self,
        checkpoint_id: String,
        cx: &mut Context<Self>,
    ) {
        self.state.right_pane.checkpoints.highlighted_checkpoint_id = Some(checkpoint_id);
        self.select_right_tab(RightPaneTab::Checkpoints, cx);
        cx.notify();
    }

    pub(crate) fn open_turn_pr_url(
        &mut self,
        pr: &zeal_protocol::TurnPullRequestRef,
        cx: &mut Context<Self>,
    ) {
        if pr.is_valid() {
            self.open_web_link(&pr.url(), cx);
        }
    }

    pub(crate) fn copy_turn_pr_url(
        &mut self,
        pr: &zeal_protocol::TurnPullRequestRef,
        cx: &mut Context<Self>,
    ) {
        if pr.is_valid() {
            let url = pr.url();
            cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
            self.state.status_message = Some(format!("Copied {url}"));
            cx.notify();
        }
    }

    pub(crate) fn open_new_right_tab(&mut self, tab: RightPaneTab, cx: &mut Context<Self>) {
        let _ = self.state.dismiss_tool_chooser(false);
        self.state.right_pane_open = true;
        self.state.saved_panes_before_focus = None;
        self.state.right_pane.open_new_tab(tab);
        self.after_right_tab_activated(tab, cx);
        if tab == RightPaneTab::Browser
            && let Some(cmd) = self.state.fresh_browser_open_command()
        {
            self.send(cmd);
        }
    }

    pub(crate) fn activate_right_tab_id(&mut self, id: u64, cx: &mut Context<Self>) {
        let _ = self.state.dismiss_tool_chooser(false);
        self.state.right_pane_open = true;
        self.state.saved_panes_before_focus = None;
        self.state.right_pane.activate_tab_id(id);
        let tab = self.state.right_pane.active_tab;
        self.after_right_tab_activated(tab, cx);
    }

    fn after_right_tab_activated(&mut self, tab: RightPaneTab, cx: &mut Context<Self>) {
        match tab {
            RightPaneTab::Terminal => self.state.input_focus = InputFocus::Terminal,
            RightPaneTab::Browser => {
                if self.state.input_focus.is_in_right_pane()
                    && !matches!(
                        self.state.input_focus,
                        InputFocus::BrowserAddress | InputFocus::BrowserPage
                    )
                {
                    self.state.input_focus = InputFocus::Composer;
                }
            }
            RightPaneTab::SideChat => {
                if self.state.input_focus.is_in_right_pane()
                    && self.state.input_focus != InputFocus::SideChatInput
                {
                    self.state.input_focus = InputFocus::Composer;
                }
            }
            _ => {
                if self.state.input_focus.is_in_right_pane() {
                    self.state.input_focus = InputFocus::Composer;
                }
            }
        }
        let (rows, cols) = self.terminal_grid();
        let cmds = commands_for_right_tab(&mut self.state, tab, rows, cols);
        self.send_commands(cmds);
        cx.notify();
    }

    pub(crate) fn close_right_tab_id(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(side) = self.state.right_pane.side(id)
            && let Some(question_seq) = side.running_question_seq()
            && let Some(session_id) = self.state.active_session_id.clone()
        {
            self.state
                .request_confirmation(PendingConfirmation::CloseRunningSideChat {
                    session_id,
                    tab_id: id,
                    question_seq,
                });
            cx.notify();
            return;
        }
        if let Some(removed) = self.state.right_pane.close_tab_id(id) {
            self.file_scrolls.remove(&id);
            self.review_list_scrolls
                .retain(|(tab_id, _), _| *tab_id != id);
            if removed.kind == RightPaneTab::Terminal {
                self.terminal_areas.remove(&id);
                if removed.instance > 1
                    && let Some(base_sid) = self.state.active_session_id.as_deref()
                {
                    let term_key = crate::right_pane::RightPaneState::terminal_key_for_entry(
                        base_sid, removed,
                    );
                    self.state.right_pane.terminals.remove(&term_key);
                    self.send(ClientCommand::CloseTerminal {
                        session_id: term_key,
                    });
                }
            }
        }
        match self.state.right_pane.visible_tab() {
            Some(RightPaneTab::Terminal) => {
                self.state.input_focus = InputFocus::Terminal;
            }
            Some(next) => {
                if self.state.input_focus.is_in_right_pane()
                    && !(self.state.input_focus == InputFocus::SideChatInput
                        && next == RightPaneTab::SideChat)
                {
                    self.state.input_focus = InputFocus::Composer;
                }
                let (rows, cols) = self.terminal_grid();
                let cmds = commands_for_right_tab(&mut self.state, next, rows, cols);
                self.send_commands(cmds);
            }
            None => {
                if self.state.active_review().is_none()
                    && self
                        .state
                        .settings
                        .parsed_config
                        .desktop
                        .close_right_pane_on_last_tab
                {
                    self.state.right_pane_open = false;
                    let _ = self.state.right_pane.close_tool_chooser();
                    self.state.tool_chooser_return_focus = None;
                }
                if self.state.input_focus.is_in_right_pane() {
                    self.state.input_focus = InputFocus::Composer;
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn restart_terminal(&mut self, cx: &mut Context<Self>) {
        if !self.state.has_workspace() {
            self.open_new_project_modal(cx);
            return;
        }
        let Some(session_id) = self.state.active_terminal_session_key() else {
            return;
        };
        let (rows, cols) = self.terminal_grid();
        self.state.input_focus = InputFocus::Terminal;
        if self.is_shell_running() {
            self.state
                .request_confirmation(PendingConfirmation::RestartTerminal {
                    session_id,
                    rows,
                    cols,
                });
        } else {
            self.state.right_pane.open_terminal(&session_id, rows, cols);
            self.send(ClientCommand::StartTerminal {
                session_id,
                cols,
                rows,
            });
        }
        cx.notify();
    }

    pub(crate) fn close_terminal(&mut self, cx: &mut Context<Self>) {
        if self.is_shell_running()
            && let Some(session_id) = self.state.active_terminal_session_key()
        {
            self.state
                .request_confirmation(PendingConfirmation::CloseTerminal { session_id });
            cx.notify();
        }
    }

    pub(crate) fn is_shell_running(&self) -> bool {
        self.state
            .active_terminal()
            .is_some_and(|screen| !screen.is_exited())
    }

    pub(crate) fn toggle_focus_mode(&mut self, cx: &mut Context<Self>) {
        let (rows, cols) = self.terminal_grid();
        let dispatch =
            apply_palette_action(&mut self.state, PaletteAction::ToggleFocusMode, rows, cols);
        self.send_commands(dispatch.commands);
        cx.notify();
    }

    fn reset_palette_scroll(&self) {
        let mut st = self.palette_scroll.0.borrow_mut();
        st.base_handle.set_offset(point(px(0.0), px(0.0)));
        st.deferred_scroll_to_item = None;
    }

    pub(crate) fn toggle_palette(&mut self, cx: &mut Context<Self>) {
        if self.state.palette.is_open() {
            self.close_palette(cx);
            return;
        }
        let _ = self.state.dismiss_tool_chooser(true);
        self.side_model_menu_tab = None;
        if self.state.search_open {
            self.state.focus_composer();
        }
        let mut items = build_palette_items(&self.state.sessions, &[]);
        for item in &mut items {
            if let Some(action) = ShortcutAction::for_palette(&item.action) {
                item.shortcut = Some(self.state.shortcuts.label(action));
            }
        }
        self.state.palette.open(items);
        self.reset_palette_scroll();
        if self.state.disconnected.is_none() {
            let _ = self.bridge.send(ClientCommand::ListSessions);
        }
        cx.notify();
    }

    pub(crate) fn close_palette(&mut self, cx: &mut Context<Self>) {
        self.state.palette.close();
        self.pending_file_query = None;
        self.reset_palette_scroll();
        cx.notify();
    }

    pub(crate) fn confirm_palette_index(&mut self, index: usize, cx: &mut Context<Self>) {
        let action = self
            .state
            .palette
            .filtered_items()
            .get(index)
            .map(|item| item.action.clone());
        self.state.palette.close();
        self.pending_file_query = None;
        self.reset_palette_scroll();
        if let Some(action) = action {
            self.dispatch_palette_action(action, cx);
        }
        cx.notify();
    }

    fn dispatch_palette_action(&mut self, action: PaletteAction, cx: &mut Context<Self>) {
        self.state.focus_composer();
        if action == PaletteAction::NewSession {
            self.create_new_session(cx);
            return;
        }
        if action == PaletteAction::ReconnectDaemon {
            self.reconnect_daemon(cx);
            return;
        }
        let switches_session = matches!(
            action,
            PaletteAction::SwitchSession(_) | PaletteAction::NewSession
        );
        if switches_session {
            self.composer_selecting = false;
            self.pending_mention_query = None;
        }
        let (rows, cols) = self.terminal_grid();
        let dispatch = apply_palette_action(&mut self.state, action, rows, cols);
        if dispatch.focus_terminal {
            self.state.input_focus = InputFocus::Terminal;
        }
        if !self.send_commands(dispatch.commands) && switches_session {
            self.state.awaiting_session_create = false;
            self.state.mark_session_switch_failed();
        }
        cx.notify();
    }

    pub(crate) fn confirm_pending_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let should_close_window = matches!(
            self.state.pending_confirmation,
            Some(PendingConfirmation::CloseWindowWithUnsavedSettings)
        );
        let discarding_settings = matches!(
            self.state.pending_confirmation,
            Some(PendingConfirmation::DiscardSettingsChanges)
        );
        if discarding_settings {
            self.capture_closing_settings();
        }
        // Like archiving one chat, taking a project out of the sidebar leaves its chats.
        let next_session = match &self.state.pending_confirmation {
            Some(PendingConfirmation::HideProject { session_ids, .. })
                if self
                    .state
                    .active_session_id
                    .as_ref()
                    .is_some_and(|active| session_ids.contains(active)) =>
            {
                self.state
                    .sessions
                    .iter()
                    .find(|s| !s.archived && !session_ids.contains(&s.session_id))
                    .map(|s| s.session_id.clone())
            }
            _ => None,
        };
        let commands = self.state.confirm_pending_action();
        if discarding_settings && !self.state.settings.open {
            self.state.focus_composer();
            self.pending_settings_focus_restore = true;
        }
        if !self.send_commands(commands) {
            self.state.in_flight = None;
        }
        if should_close_window {
            self.close_browser_watch();
            window.remove_window();
            return;
        }
        if let Some(next_id) = next_session {
            self.switch_to_session(next_id, cx);
        }
        cx.notify();
    }

    pub(crate) fn submit_side_chat(&mut self, cx: &mut Context<Self>) {
        if let Some(tab_id) = self.state.right_pane.active_side_tab_id() {
            self.submit_side_chat_tab(tab_id, cx);
        }
    }

    pub(crate) fn submit_side_chat_tab(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        if self.state.right_pane.is_any_side_chat_busy() {
            self.state.status_message = Some(
                "Another Side Chat is waiting for an answer; keep editing or wait to send."
                    .to_string(),
            );
            cx.notify();
            return;
        }
        let Some((raw, attachments, quote)) = self.state.right_pane.side(tab_id).map(|s| {
            (
                s.draft.trim().to_string(),
                s.attachments.clone(),
                s.quote.clone(),
            )
        }) else {
            return;
        };
        if raw.is_empty() && attachments.is_empty() {
            return;
        }
        let content =
            format_prompt_with_attachments(&raw, &attachments, &self.state.workspace_root);
        if let Some(q) = quote.as_deref() {
            let q_chars = q.chars().count();
            if q_chars > crate::right_pane::MAX_SIDE_QUOTE_CHARS
                || q_chars.saturating_add(content.chars().count())
                    > crate::right_pane::MAX_SIDE_COMBINED_CHARS
            {
                self.state.status_message = Some(format!(
                    "Rejected: quoted excerpt is too long ({q_chars} chars); shorten it to {} chars or fewer.",
                    crate::right_pane::MAX_SIDE_QUOTE_CHARS
                ));
                cx.notify();
                return;
            }
        }
        let Some(sid) = self.state.active_session_id.clone() else {
            return;
        };
        self.state.pin_side_targets();
        let Some(cmd) = self
            .state
            .right_pane
            .side(tab_id)
            .map(|s| s.build_send_command(&sid, content, false))
        else {
            return;
        };
        if self.send(cmd)
            && let Some(side) = self.state.right_pane.side_mut(tab_id)
        {
            side.mark_sent();
        }
        cx.notify();
    }

    /// Changes the text of the input that has the keys.
    fn edit_text(
        &mut self,
        target: KeyTarget,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut String),
    ) {
        match target {
            KeyTarget::Palette => {
                let mut query = self.state.palette.query().to_string();
                edit(&mut query);
                self.state.palette.set_query(query.clone());
                if query.trim().is_empty() {
                    self.pending_file_query = None;
                    self.state.palette.set_files([]);
                } else {
                    self.pending_file_query = Some((query, Instant::now() + MENTION_DEBOUNCE));
                }
            }
            KeyTarget::Search => {
                edit(&mut self.state.search_query);
                self.schedule_search_refresh();
            }
            KeyTarget::SideChat => edit(&mut self.state.right_pane.active_side_mut().draft),
            KeyTarget::ThreadFilter => edit(&mut self.state.left_pane.thread_filter),
            KeyTarget::ThreadRename => edit(&mut self.state.left_pane.rename_draft),
            KeyTarget::ProjectRename => edit(&mut self.state.left_pane.project_rename_draft),
            KeyTarget::LinkPrInput => {
                edit(&mut self.state.link_pr_input);
                self.state.refresh_link_pr_preview();
            }
            KeyTarget::BranchPicker => {
                if let Some(mut query) = self.state.branch_picker.as_ref().map(|p| p.query.clone())
                {
                    edit(&mut query);
                    self.state.set_branch_query(&query);
                    self.branch_picker_scroll
                        .set_offset(point(px(0.0), px(0.0)));
                }
            }
            KeyTarget::ModelSearch => {
                edit(&mut self.state.model_search_query);
                self.model_picker_selected = 0;
                self.model_picker_notice = None;
                self.model_list_scroll.set_offset(point(px(0.0), px(0.0)));
            }
            KeyTarget::Composer => {
                edit(&mut self.state.composer_text);
                self.schedule_mention_refresh();
            }
            KeyTarget::Settings => self.edit_settings_text(edit),
            // The URL bar and the page get their keys in `views/browser.rs`.
            KeyTarget::Confirmation
            | KeyTarget::Onboarding
            | KeyTarget::NewProjectModal
            | KeyTarget::Connections
            | KeyTarget::PermissionReview
            | KeyTarget::Terminal
            | KeyTarget::BrowserAddress
            | KeyTarget::BrowserPage
            | KeyTarget::ActivityTrigger
            | KeyTarget::ActivityPanel
            | KeyTarget::PullReview
            | KeyTarget::MessageAction
            | KeyTarget::Conversation
            | KeyTarget::RightToolChooser => return,
        }
        cx.notify();
    }

    fn edit_settings_text(&mut self, edit: impl FnOnce(&mut String)) {
        match self.state.settings.focus {
            SettingsFocus::None => {}
            SettingsFocus::RawToml | SettingsFocus::SkillEditor | SettingsFocus::NewSkillBody => {}
            SettingsFocus::ApiKey(_) => self.state.settings.edit_api_key(edit),
            SettingsFocus::AccountName => edit(&mut self.state.settings.account_form.name),
            SettingsFocus::AccountFolder => edit(&mut self.state.settings.account_form.folder),
            SettingsFocus::NewSkillName => edit(&mut self.state.settings.new_skill_form.name),
            SettingsFocus::NewSkillDescription => {
                edit(&mut self.state.settings.new_skill_form.description)
            }
            SettingsFocus::AccentHex => edit(&mut self.state.settings.accent_input),
            SettingsFocus::DefaultModel => edit(&mut self.state.settings.default_model_input),
            SettingsFocus::AllowlistHost => edit(&mut self.state.settings.host_input),
            SettingsFocus::MemoryFilter => edit(&mut self.state.settings.memory_filter),
            SettingsFocus::HistorySearch => edit(&mut self.state.settings.history_query),
            SettingsFocus::AuditFilter => edit(&mut self.state.settings.audit_filter),
            SettingsFocus::AllowedOrigin => edit(&mut self.state.settings.allowed_origin_input),
            SettingsFocus::BlockedOrigin => edit(&mut self.state.settings.blocked_origin_input),
            SettingsFocus::NewTabUrl => edit(self.state.settings.new_tab_input_mut()),
            SettingsFocus::SectionSearch => {
                edit(&mut self.state.settings.section_search);
                self.state.settings.search_index = 0;
                self.settings_nav_position = None;
            }
            SettingsFocus::ProjectSearch => edit(&mut self.state.projects_page.search),
            SettingsFocus::ArchiveSearch => edit(&mut self.state.projects_page.archive_search),
            SettingsFocus::SkillsSearch => edit(&mut self.state.settings.skills_search),
            SettingsFocus::PluginsSearch => edit(&mut self.state.settings.plugins_search),
            SettingsFocus::McpSearch => edit(&mut self.state.settings.mcp_search),
            SettingsFocus::HooksSearch => edit(&mut self.state.settings.hooks_search),
            SettingsFocus::GitHubSearch => edit(&mut self.state.settings.github_search),
        }
    }

    /// Edits the multi-line editor with the focus. Returns `false` if there is none.
    fn edit_at_cursor(
        &mut self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut TextCursor, &mut String),
    ) -> bool {
        let Some(line) = self.state.settings.edit_at_cursor(edit) else {
            return false;
        };
        if self.state.settings.focus != SettingsFocus::NewSkillBody {
            self.editor_scroll.scroll_to_item(line);
        }
        cx.notify();
        true
    }

    fn handle_settings_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let key = ks.key.as_str();
        let primary_mod = ks.modifiers.control || ks.modifiers.platform;

        if key == "escape" && self.dismiss_settings_menus() {
            cx.notify();
            return;
        }
        if !primary_mod
            && matches!(key, "up" | "down")
            && self.state.settings.focus == SettingsFocus::None
            && !self.state.settings.raw_editor_open
        {
            self.state.settings.focus = SettingsFocus::SectionSearch;
            self.state.settings.search_index = self.state.settings.section.index();
        }
        if primary_mod && !ks.modifiers.alt && key.eq_ignore_ascii_case("f") {
            self.dismiss_settings_menus();
            self.state.settings.focus = SettingsFocus::SectionSearch;
            self.state.settings.search_index = if self.state.settings.section_search.is_empty() {
                self.state.settings.section.index()
            } else {
                0
            };
            cx.notify();
            return;
        }
        if self.state.settings.focus == SettingsFocus::SectionSearch
            && matches!(key, "up" | "down" | "enter" | "escape")
        {
            let settings = &mut self.state.settings;
            let hits = SettingsSection::results(&settings.section_search);
            let count = hits.len() + usize::from(settings.raw_match());
            match key {
                "escape" => {
                    if settings.section_search.is_empty() {
                        settings.focus = if settings.raw_editor_open {
                            SettingsFocus::RawToml
                        } else {
                            SettingsFocus::None
                        };
                    }
                    settings.section_search.clear();
                    settings.search_index = 0;
                }
                "enter" => {
                    if let Some(&(page, row)) = hits.get(settings.search_index) {
                        self.navigate_settings(page, row, cx);
                    } else if settings.raw_match() {
                        self.open_settings_raw();
                    }
                }
                "up" => settings.search_index = settings.search_index.saturating_sub(1),
                _ => {
                    settings.search_index = (settings.search_index + 1).min(count.saturating_sub(1))
                }
            }
            cx.notify();
            return;
        }
        if primary_mod && !ks.modifiers.alt {
            if self.state.shortcuts.action_for(key, ks.modifiers.shift)
                == Some(ShortcutAction::Settings)
            {
                self.request_close_settings(cx);
                return;
            }
            // Ctrl+D and the like, which scroll where no text is typed.
            if let Some(movement) =
                self.state
                    .movement(key, ks.modifiers.control, false, ks.modifiers.shift)
            {
                scroll_by(self.page_scroll(), movement);
                cx.notify();
                return;
            }
            if key.eq_ignore_ascii_case("s") {
                if self.state.settings.raw_editor_open {
                    self.save_raw_settings_editor(cx);
                } else if self.state.settings.focus == SettingsFocus::SkillEditor {
                    if let Some(cmd) = self.state.settings.build_save_selected_skill_command()
                        && !self.send(cmd)
                    {
                        self.state.settings.saving_skill = false;
                    }
                    cx.notify();
                }
                return;
            }
            if key.eq_ignore_ascii_case("v") {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    if self.edit_at_cursor(cx, |cursor, input| cursor.insert(input, &text)) {
                        return;
                    }
                    let text = sanitize_single_line(&text);
                    self.edit_text(KeyTarget::Settings, cx, |input| input.push_str(&text));
                }
                return;
            }
            return;
        }

        let modifiers = ks.modifiers;
        if !modifiers.platform {
            let movement =
                self.state
                    .movement(key, modifiers.control, modifiers.alt, modifiers.shift);
            if let Some(movement) = movement {
                scroll_by(self.page_scroll(), movement);
                cx.notify();
                return;
            }
        }

        let step = match key {
            "left" => Some(CursorStep::Left),
            "right" => Some(CursorStep::Right),
            "up" => Some(CursorStep::Up),
            "down" => Some(CursorStep::Down),
            "home" => Some(CursorStep::LineStart),
            "end" => Some(CursorStep::LineEnd),
            _ => None,
        };
        let edited = self.edit_at_cursor(cx, |cursor, input| match (key, step) {
            (_, Some(step)) => cursor.step(input, step),
            ("backspace", _) => cursor.backspace(input),
            ("delete", _) => cursor.delete(input),
            ("enter", _) => cursor.insert(input, "\n"),
            ("space", _) => cursor.insert(input, " "),
            ("tab", _) => cursor.insert(input, "    "),
            ("escape", _) => {}
            _ => cursor.insert(input, ks.key_char.as_deref().unwrap_or_default()),
        });
        if edited && key != "escape" {
            return;
        }

        match key {
            "escape" => {
                if self.state.provider_login.dismiss_sign_out_confirmation() {
                    cx.notify();
                    return;
                }
                if self.state.settings.account_form.backend.is_some() {
                    self.state.settings.cancel_account_form();
                    cx.notify();
                    return;
                }
                let search = match self.state.settings.focus {
                    SettingsFocus::ProjectSearch => Some(&mut self.state.projects_page.search),
                    SettingsFocus::ArchiveSearch => {
                        Some(&mut self.state.projects_page.archive_search)
                    }
                    focus => self.state.settings.extension_search_mut(focus),
                };
                if let Some(search) = search.filter(|search| !search.is_empty()) {
                    search.clear();
                    cx.notify();
                } else {
                    self.request_close_settings(cx);
                }
            }
            "backspace" => self.edit_text(KeyTarget::Settings, cx, |input| {
                input.pop();
            }),
            "enter" => match self.state.settings.focus {
                SettingsFocus::ApiKey(_) => self.submit_api_key(cx),
                SettingsFocus::AccountName | SettingsFocus::AccountFolder => {
                    self.submit_account_form(cx)
                }
                SettingsFocus::AccentHex => self.apply_accent_input(cx),
                SettingsFocus::DefaultModel => self.apply_default_model_input(cx),
                SettingsFocus::AllowedOrigin => self.add_origin(OriginList::Allowed, cx),
                SettingsFocus::BlockedOrigin => self.add_origin(OriginList::Blocked, cx),
                SettingsFocus::NewTabUrl => self.save_new_tab_url(cx),
                SettingsFocus::AllowlistHost => self.add_allowlist_host(cx),
                SettingsFocus::HistorySearch => self.search_history(cx),
                SettingsFocus::MemoryFilter => {
                    if let Some(sid) = self.state.active_session_id.clone() {
                        let cmd = self.state.settings.build_list_memories_command(&sid);
                        self.send(cmd);
                        cx.notify();
                    }
                }
                _ => {}
            },
            "tab"
                if matches!(
                    self.state.settings.focus,
                    SettingsFocus::AccountName | SettingsFocus::AccountFolder
                ) =>
            {
                let focus = &mut self.state.settings.focus;
                *focus = if *focus == SettingsFocus::AccountName {
                    SettingsFocus::AccountFolder
                } else {
                    SettingsFocus::AccountName
                };
                cx.notify();
            }
            "space" => self.edit_text(KeyTarget::Settings, cx, |input| input.push(' ')),
            _ => {
                if let Some(text) = ks.key_char.as_deref() {
                    self.edit_text(KeyTarget::Settings, cx, |input| input.push_str(text));
                }
            }
        }
    }

    /// Whether Tab moves on from the composer to the buttons of a visible Review tab.
    fn review_takes_tab(&self) -> bool {
        self.state.key_target() == KeyTarget::Composer
            && self.state.right_pane_open
            && self.state.right_pane.is_showing_tab(RightPaneTab::Diffs)
    }

    /// Keyboard focus for the sign-in buttons. Returns `true` if the key is used up.
    fn handle_button_focus_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // A confirmation dialog owns Enter and Escape, even over the button that opened it.
        if self.state.pending_confirmation.is_some() {
            self.button_key_down = false;
            return false;
        }
        let ks = &event.keystroke;
        let modified = ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform;
        if self.context_ring_focus.is_focused(window) && !modified {
            match ks.key.as_str() {
                "escape" => {
                    if self.state.handle_context_ring_escape() {
                        cx.notify();
                        return true;
                    }
                    self.focus_handle.focus(window);
                    self.state.set_context_ring_focused(false);
                    cx.notify();
                    return true;
                }
                "enter" | "space" => {
                    if !event.is_held && self.state.toggle_context_ring_popover() {
                        cx.notify();
                    }
                    return true;
                }
                "tab" => {
                    if !ks.modifiers.shift && self.review_takes_tab() {
                        window.focus_next();
                        self.sync_review_list_focus_entry(window, true);
                    } else {
                        self.focus_handle.focus(window);
                    }
                    self.state.set_context_ring_focused(false);
                    cx.notify();
                    return true;
                }
                _ => {}
            }
        }
        if self.review_list_focus.is_focused(window)
            && !modified
            && self.handle_review_list_focus_key(event, window, cx)
        {
            return true;
        }
        let settings = &self.state.settings;
        let button_focused = window
            .focused(cx)
            .is_some_and(|focused| focused != self.focus_handle);
        let tab_cycles = (self.state.setup.open && self.state.setup.step == SetupStep::Agent)
            || (settings.open
                && !settings.raw_editor_open
                && !matches!(
                    settings.focus,
                    SettingsFocus::RawToml
                        | SettingsFocus::SkillEditor
                        | SettingsFocus::NewSkillBody
                ))
            || (!settings.open && self.state.input_focus == InputFocus::Conversation)
            || (button_focused && self.review_takes_tab());
        let modified = ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform;
        match focus_key(
            &ks.key,
            ks.modifiers.shift,
            modified,
            tab_cycles,
            button_focused,
        ) {
            Some(FocusKey::Next) => {
                window.focus_next();
                self.sync_review_list_focus_entry(window, true);
            }
            Some(FocusKey::Previous) => {
                window.focus_prev();
                self.sync_review_list_focus_entry(window, false);
            }
            Some(FocusKey::Activate) => self.button_key_down = true,
            Some(FocusKey::Release) => {
                self.focus_handle.focus(window);
                cx.notify();
                return false;
            }
            None => return false,
        }
        cx.notify();
        true
    }

    /// Initializes `focused_row` and reveals it when Tab/Shift+Tab lands on the Review list.
    fn sync_review_list_focus_entry(&mut self, window: &mut Window, forward: bool) {
        if !self.review_list_focus.is_focused(window) {
            return;
        }
        let Some(tab_id) = self.state.right_pane.active_diffs_tab_id() else {
            return;
        };
        let Some(mode) = self
            .state
            .right_pane
            .diffs(tab_id)
            .map(|d| d.active_review_mode())
        else {
            return;
        };
        let Some((scroll_handle, Some(rows))) = self
            .review_list_scrolls
            .get(&(tab_id, mode))
            .map(|(h, r)| (h.clone(), r.clone()))
        else {
            if forward {
                window.focus_next();
            } else {
                window.focus_prev();
            }
            return;
        };
        let next = self.state.right_pane.diffs_mut(tab_id).and_then(|d| {
            if d.focused_row.is_none() {
                d.step_review_focus(&rows.rows, forward)
            } else {
                d.focused_row
            }
        });
        if let Some(idx) = next {
            scroll_handle.scroll_to_item(idx, gpui::ScrollStrategy::Center);
        } else if forward {
            window.focus_next();
        } else {
            window.focus_prev();
        }
    }

    /// Handles keyboard navigation and activation inside the virtualized Review list.
    fn handle_review_list_focus_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let ks = &event.keystroke;
        let Some(tab_id) = self.state.right_pane.active_diffs_tab_id() else {
            self.focus_handle.focus(window);
            cx.notify();
            return true;
        };
        let Some(mode) = self
            .state
            .right_pane
            .diffs(tab_id)
            .map(|d| d.active_review_mode())
        else {
            return false;
        };
        let rows_and_handle = self
            .review_list_scrolls
            .get(&(tab_id, mode))
            .and_then(|(h, r)| r.clone().map(|rows| (h.clone(), rows)));

        match ks.key.as_str() {
            "escape" => {
                if let Some(diffs) = self.state.right_pane.diffs_mut(tab_id) {
                    diffs.focused_row = None;
                }
                self.focus_handle.focus(window);
                cx.notify();
                true
            }
            "tab" => {
                let forward = !ks.modifiers.shift;
                let moved = rows_and_handle.as_ref().and_then(|(handle, rows)| {
                    let next = self
                        .state
                        .right_pane
                        .diffs_mut(tab_id)?
                        .step_review_focus(&rows.rows, forward)?;
                    handle.scroll_to_item(next, gpui::ScrollStrategy::Center);
                    Some(next)
                });
                if moved.is_none() {
                    if forward {
                        window.focus_next();
                    } else {
                        window.focus_prev();
                    }
                }
                cx.notify();
                true
            }
            "down" | "up" => {
                let down = ks.key == "down";
                if let Some((handle, rows)) = rows_and_handle
                    && let Some(next) = self
                        .state
                        .right_pane
                        .diffs_mut(tab_id)
                        .and_then(|d| d.move_review_focus_arrow(&rows.rows, down))
                {
                    handle.scroll_to_item(next, gpui::ScrollStrategy::Center);
                }
                cx.notify();
                true
            }
            "home" | "end" => {
                let first = ks.key == "home";
                if let Some((handle, rows)) = rows_and_handle
                    && let Some(next) = self
                        .state
                        .right_pane
                        .diffs_mut(tab_id)
                        .and_then(|d| d.focus_review_edge(&rows.rows, first))
                {
                    handle.scroll_to_item(next, gpui::ScrollStrategy::Center);
                }
                cx.notify();
                true
            }
            "enter" | "space" => {
                if !event.is_held
                    && let Some((_, rows)) = rows_and_handle
                    && let Some(focused) = self
                        .state
                        .right_pane
                        .diffs(tab_id)
                        .and_then(|d| d.focused_row)
                    && let Some(row) = rows.rows.get(focused)
                {
                    match row {
                        crate::right_pane::ReviewRow::ChangeFile { entry, .. } => {
                            right_pane::toggle_change_file(
                                self,
                                tab_id,
                                mode == crate::right_pane::ReviewListMode::Branch,
                                &entry.path,
                            );
                        }
                        crate::right_pane::ReviewRow::WorktreeFile { path, .. } => {
                            if let Some(diffs) = self.state.right_pane.diffs_mut(tab_id) {
                                diffs.toggle_worktree_expand(path);
                            }
                        }
                        crate::right_pane::ReviewRow::HunkHeader {
                            interactive: true,
                            hunk_id,
                            ..
                        } => {
                            if let Some(diffs) = self.state.right_pane.diffs_mut(tab_id) {
                                diffs.toggle_hunk(hunk_id);
                            }
                        }
                        _ => {}
                    }
                    cx.notify();
                }
                true
            }
            _ => false,
        }
    }

    /// Closes the overflow menu of every Review tab. Returns `true` if one was open.
    fn close_review_menus(&mut self) -> bool {
        let mut closed = false;
        for diffs in self.state.right_pane.iter_diffs_mut() {
            closed |= std::mem::take(&mut diffs.header_menu);
        }
        closed
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let key = ks.key.as_str();
        let shift = ks.modifiers.shift;
        let primary_mod = ks.modifiers.control || ks.modifiers.platform;
        if self.handle_button_focus_key(event, window, cx) {
            return;
        }
        let mut target = self.state.key_target();
        let menu_was_open = self.state.autonomy_menu_open
            || self.state.model_menu_open
            || self.side_model_menu_tab.is_some();
        self.last_caret_activity = Instant::now();
        self.caret_visible = true;
        if self.state.autonomy_menu_open {
            self.state.autonomy_menu_open = false;
            cx.notify();
        }
        if self.state.account_menu_open {
            self.state.account_menu_open = false;
            cx.notify();
            if key == "escape" {
                return;
            }
        }
        if !self.state.settings.open
            && (self.state.model_menu_open || self.side_model_menu_tab.is_some())
        {
            match key {
                "escape" => {
                    self.dismiss_model_picker(true);
                    cx.notify();
                    return;
                }
                "up" | "down" => {
                    let rows = self.visible_model_rows();
                    let delta = if key == "up" { -1 } else { 1 };
                    let next = move_picker_index(self.model_picker_selected, delta, rows.len());
                    self.model_picker_selected = next;
                    if let Some(row) = rows.get(next) {
                        self.model_list_scroll.scroll_to_item(row.list_child_index);
                    }
                    cx.notify();
                    return;
                }
                "enter" => {
                    if !event.is_held {
                        let rows = self.visible_model_rows();
                        let idx = clamp_picker_index(self.model_picker_selected, rows.len());
                        if let Some(row) = rows.get(idx) {
                            let spec = row.spec.clone();
                            self.select_model_spec(&spec, cx);
                        }
                    }
                    // Always consume Enter while a model picker is open so it cannot submit a draft.
                    return;
                }
                "backspace"
                    if self.side_model_menu_tab.is_some() && !self.state.model_menu_open =>
                {
                    self.state.model_search_query.pop();
                    self.model_picker_selected = 0;
                    self.model_picker_notice = None;
                    self.model_list_scroll.set_offset(point(px(0.0), px(0.0)));
                    cx.notify();
                    return;
                }
                "space"
                    if self.side_model_menu_tab.is_some()
                        && !self.state.model_menu_open
                        && !primary_mod =>
                {
                    self.state.model_search_query.push(' ');
                    self.model_picker_selected = 0;
                    self.model_picker_notice = None;
                    self.model_list_scroll.set_offset(point(px(0.0), px(0.0)));
                    cx.notify();
                    return;
                }
                _ if self.side_model_menu_tab.is_some()
                    && !self.state.model_menu_open
                    && !primary_mod =>
                {
                    if let Some(text) = ks.key_char.as_deref()
                        && !text.is_empty()
                        && !text.chars().all(char::is_control)
                    {
                        self.state.model_search_query.push_str(text);
                        self.model_picker_selected = 0;
                        self.model_picker_notice = None;
                        self.model_list_scroll.set_offset(point(px(0.0), px(0.0)));
                        cx.notify();
                        return;
                    }
                }
                _ => {}
            }
        }

        if target == KeyTarget::Confirmation {
            if key == "escape" {
                self.state.cancel_confirmation();
                cx.notify();
            } else if key == "enter" && !event.is_held {
                self.confirm_pending_action(window, cx);
            }
            return;
        }
        if (target == KeyTarget::Onboarding || self.state.setup.resolving)
            && self.state.pending_approvals.is_empty()
        {
            self.handle_onboarding_key(event, cx);
            return;
        }
        if target == KeyTarget::NewProjectModal {
            if key == "escape" {
                self.state.new_project_modal.close();
                cx.notify();
            } else if key == "enter" && !event.is_held {
                self.submit_new_project(cx);
            } else if key == "tab" {
                let next_focus = match self.state.new_project_modal.focus {
                    NewProjectField::Name => NewProjectField::Folder,
                    NewProjectField::Folder => NewProjectField::Name,
                };
                self.state.new_project_modal.set_focus(next_focus);
                cx.notify();
            } else if key == "left" {
                self.state.new_project_modal.move_left();
                cx.notify();
            } else if key == "right" {
                self.state.new_project_modal.move_right();
                cx.notify();
            } else if key == "home" {
                self.state.new_project_modal.move_home();
                cx.notify();
            } else if key == "end" {
                self.state.new_project_modal.move_end();
                cx.notify();
            } else if key == "delete" {
                self.state.new_project_modal.delete();
                cx.notify();
            } else if key == "backspace" {
                self.state.new_project_modal.backspace();
                cx.notify();
            } else if key.eq_ignore_ascii_case("v") && primary_mod {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    let clean: String =
                        text.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
                    self.state.new_project_modal.insert_str(&clean);
                    cx.notify();
                }
            } else if !primary_mod
                && !ks.modifiers.alt
                && let Some(ch) = ks.key_char.as_deref()
                && !ch.is_empty()
                && !ch.chars().all(char::is_control)
            {
                self.state.new_project_modal.insert_str(ch);
                cx.notify();
            }
            return;
        }
        // Keys inside the Permission Review modal never reach the hub, settings, or composer.
        if target == KeyTarget::PermissionReview {
            if key == "escape" {
                self.close_permission_review(cx);
                return;
            }
            if key == "tab" && self.state.pending_approvals.len() > 1 {
                if shift {
                    self.state.select_prev_approval();
                } else {
                    self.state.select_next_approval();
                }
                self.permission_scroll
                    .set_offset(gpui::point(px(0.0), px(0.0)));
                cx.notify();
                return;
            }
            if primary_mod && !ks.modifiers.alt {
                if let Some(req_id) = self
                    .state
                    .active_pending_approval()
                    .map(|a| a.request_id.clone())
                {
                    if key.eq_ignore_ascii_case("y") {
                        let scope = if shift {
                            zeal_protocol::PermissionScope::Session
                        } else {
                            zeal_protocol::PermissionScope::Once
                        };
                        self.approve_pending_permission(&req_id, scope, cx);
                        return;
                    }
                    if key.eq_ignore_ascii_case("x") {
                        self.deny_pending_permission(&req_id, cx);
                        return;
                    }
                }
            }
            let movement = match key {
                "up" => Some(Movement::Up),
                "down" => Some(Movement::Down),
                "pageup" => Some(Movement::PageUp),
                "pagedown" => Some(Movement::PageDown),
                "home" => Some(Movement::First),
                "end" => Some(Movement::Last),
                _ if !ks.modifiers.platform => self.state.movement(
                    key,
                    ks.modifiers.control,
                    ks.modifiers.alt,
                    ks.modifiers.shift,
                ),
                _ => None,
            };
            if let Some(movement) = movement {
                scroll_by(&self.permission_scroll, movement);
                cx.notify();
            }
            return;
        }
        // Keys inside the Plugins & Connections hub never reach Settings or the composer.
        if target == KeyTarget::Connections {
            self.handle_connections_key(event, cx);
            return;
        }
        // Keys typed in Settings never reach the terminal, side chat, or composer.
        if target == KeyTarget::Settings {
            self.handle_settings_key(event, cx);
            return;
        }
        // A page under the user's control gets every key but the one that hides it.
        if target == KeyTarget::BrowserPage
            && !(primary_mod
                && !ks.modifiers.alt
                && self.state.shortcuts.action_for(key, shift) == Some(ShortcutAction::RightPane))
        {
            self.handle_page_key(event, cx);
            return;
        }
        if target == KeyTarget::BrowserAddress {
            if !(primary_mod && !ks.modifiers.alt && self.handle_global_shortcut(key, shift, cx)) {
                self.handle_address_key(event, cx);
            }
            return;
        }
        // The terminal gets all other keys, also Ctrl+C, Ctrl+K, Tab and Escape.
        if target == KeyTarget::Terminal && self.handle_terminal_key(event, cx) {
            return;
        }
        if primary_mod && !ks.modifiers.alt && self.handle_global_shortcut(key, shift, cx) {
            return;
        }
        if target == KeyTarget::Terminal {
            return;
        }
        if target == KeyTarget::BranchPicker && matches!(key, "escape" | "up" | "down" | "enter") {
            match key {
                "escape" => self.state.escape_branch_picker(),
                "enter" => {
                    if let Some(selected) = self.state.branch_picker.as_ref().map(|p| p.selected)
                        && !event.is_held
                    {
                        self.activate_branch_row(selected, cx);
                    }
                }
                _ => {
                    if let Some(picker) = self.state.branch_picker.as_mut() {
                        picker.move_selection(if key == "up" { -1 } else { 1 });
                        // The pinned action is outside the list.
                        if picker.selected < picker.matches().len() {
                            self.branch_picker_scroll.scroll_to_item(picker.selected);
                        }
                    }
                }
            }
            cx.notify();
            return;
        }
        if target == KeyTarget::RightToolChooser {
            match key {
                "escape" => self.dismiss_tool_chooser(true, cx),
                "up" => {
                    self.state.right_pane.tool_chooser.move_selection(-1);
                    cx.notify();
                }
                "down" => {
                    self.state.right_pane.tool_chooser.move_selection(1);
                    cx.notify();
                }
                "home" => {
                    self.state.right_pane.tool_chooser.select_first();
                    cx.notify();
                }
                "end" => {
                    self.state.right_pane.tool_chooser.select_last();
                    cx.notify();
                }
                "enter" | "space" if !event.is_held => {
                    let tab = self.state.right_pane.tool_chooser.selected_tab();
                    self.select_tool_from_chooser(tab, cx);
                }
                _ if !primary_mod && !ks.modifiers.alt => {
                    if let Some(tab) =
                        crate::right_pane::ToolChooserState::tab_for_shortcut_digit(key)
                    {
                        self.select_tool_from_chooser(tab, cx);
                    }
                }
                _ => {}
            }
            return;
        }
        if key == "escape" && self.state.close_message_menu() {
            cx.notify();
            return;
        }
        if key == "escape" && self.state.left_pane.project_menu_workspace.is_some() {
            self.state.left_pane.close_project_menu();
            self.focus_handle.focus(window);
            cx.notify();
            return;
        }
        if self.state.right_pane.split_menu_open {
            let right_w = compute_pane_widths_with_overrides(
                f32::from(window.viewport_size().width),
                self.state.left_pane_open,
                self.state.right_pane_open,
                self.left_pane_width_override,
                self.right_pane_width_override,
            )
            .1;
            match key {
                "escape" => {
                    self.state.right_pane.close_split_menu();
                    cx.notify();
                    return;
                }
                "up" => {
                    self.state.right_pane.move_split_menu_selection(-1, right_w);
                    cx.notify();
                    return;
                }
                "down" => {
                    self.state.right_pane.move_split_menu_selection(1, right_w);
                    cx.notify();
                    return;
                }
                "home" => {
                    self.state.right_pane.select_split_menu_first(right_w);
                    cx.notify();
                    return;
                }
                "end" => {
                    self.state.right_pane.select_split_menu_last(right_w);
                    cx.notify();
                    return;
                }
                "enter" | "space" if !event.is_held => {
                    if self.state.right_pane.activate_split_menu_selection(right_w) {
                        cx.notify();
                    }
                    return;
                }
                _ => {}
            }
        }
        if self.state.right_pane.browser.overflow_open && key == "escape" {
            self.state.right_pane.browser.overflow_open = false;
            cx.notify();
            return;
        }
        if key == "escape" && self.close_review_menus() {
            self.focus_handle.focus(window);
            cx.notify();
            return;
        }
        if ks.modifiers.alt
            && matches!(key, "[" | "]")
            && self.state.right_pane_open
            && let (Some(l), Some(r)) = self.state.right_pane.current_visible_ids()
        {
            let delta = if key == "[" { -0.05 } else { 0.05 };
            let next = self.state.right_pane.pair_divider_fraction(l, r) + delta;
            let inner_w = self.right_pane_width_override.unwrap_or(720.0);
            self.state
                .right_pane
                .set_pair_divider_fraction(l, r, next, inner_w);
            cx.notify();
            return;
        }
        if self.state.right_pane.tab_overflow_open {
            match key {
                "escape" => {
                    self.state.right_pane.close_tab_overflow();
                    cx.notify();
                    return;
                }
                "up" => {
                    self.state.right_pane.move_tab_overflow_selection(-1);
                    cx.notify();
                    return;
                }
                "down" => {
                    self.state.right_pane.move_tab_overflow_selection(1);
                    cx.notify();
                    return;
                }
                "enter" => {
                    if let Some(entry) = self
                        .state
                        .right_pane
                        .tab_entries
                        .get(self.state.right_pane.tab_overflow_selected)
                        .copied()
                    {
                        self.state.right_pane.close_tab_overflow();
                        self.activate_right_tab_id(entry.id, cx);
                    }
                    return;
                }
                _ => {}
            }
        }
        if self.state.right_pane_open
            && let Some(diff_tab_id) = self.state.right_pane.active_diffs_tab_id()
            && let Some(menu) = self
                .state
                .right_pane
                .diffs(diff_tab_id)
                .and_then(|d| d.branch.menu)
        {
            let options = self
                .state
                .right_pane
                .diffs(diff_tab_id)
                .map(|d| d.branch.menu_options(menu.side))
                .unwrap_or_default();
            // The base menu can end with "Use as default for this project".
            let save_row = menu.side == crate::right_pane::BranchMenuSide::Base
                && self.state.project_base_candidate(diff_tab_id).is_some();
            let count = options.len() + usize::from(save_row);
            match key {
                "escape" => {
                    if let Some(d) = self.state.right_pane.diffs_mut(diff_tab_id) {
                        d.branch.menu = None;
                    }
                    cx.notify();
                    return;
                }
                "up" if count > 0 => {
                    if let Some(d) = self.state.right_pane.diffs_mut(diff_tab_id)
                        && let Some(m) = d.branch.menu.as_mut()
                    {
                        m.selected_index = if m.selected_index == 0 {
                            count - 1
                        } else {
                            m.selected_index - 1
                        };
                        self.branch_menu_scroll.scroll_to_item(m.selected_index);
                    }
                    cx.notify();
                    return;
                }
                "down" if count > 0 => {
                    if let Some(d) = self.state.right_pane.diffs_mut(diff_tab_id)
                        && let Some(m) = d.branch.menu.as_mut()
                    {
                        m.selected_index = (m.selected_index + 1) % count;
                        self.branch_menu_scroll.scroll_to_item(m.selected_index);
                    }
                    cx.notify();
                    return;
                }
                "enter" if save_row && menu.selected_index == options.len() => {
                    if let Some(cmd) = self.state.save_project_base(diff_tab_id) {
                        self.send(cmd);
                    }
                    cx.notify();
                    return;
                }
                "enter" if count > 0 => {
                    let choice = options.get(menu.selected_index).cloned().flatten();
                    if let Some(d) = self.state.right_pane.diffs_mut(diff_tab_id) {
                        match menu.side {
                            crate::right_pane::BranchMenuSide::Branch => {
                                d.branch.select_branch(choice);
                            }
                            crate::right_pane::BranchMenuSide::Base => {
                                d.branch.select_base(choice);
                            }
                        }
                    }
                    if let Some(cmd) = self.state.request_branch_changes(diff_tab_id, None) {
                        self.send(cmd);
                    }
                    cx.notify();
                    return;
                }
                _ => {}
            }
        }
        if key == "escape" && self.state.handle_activity_escape() {
            cx.notify();
            return;
        }
        if key == "escape" && self.escape_pull_review(cx) {
            return;
        }
        if target == KeyTarget::ActivityTrigger {
            if matches!(key, "enter" | "space") && !event.is_held {
                self.toggle_activity(cx);
            } else if key == "escape" {
                self.state.focus_composer();
                cx.notify();
            }
            return;
        }
        if target == KeyTarget::ActivityPanel {
            return;
        }
        if target == KeyTarget::PullReview {
            self.handle_pull_review_key(event, cx);
            return;
        }

        if target == KeyTarget::MessageAction {
            if let Some(focused) = self.state.focused_message_action {
                match key {
                    "tab" if !primary_mod && !ks.modifiers.alt => {
                        if !self.state.step_message_action_focus(shift) && !shift {
                            self.context_ring_focus.focus(window);
                            self.state.set_context_ring_focused(true);
                        }
                        cx.notify();
                        return;
                    }
                    "left" if !primary_mod && !ks.modifiers.alt => {
                        self.state.step_message_action_focus(true);
                        cx.notify();
                        return;
                    }
                    "right" if !primary_mod && !ks.modifiers.alt => {
                        self.state.step_message_action_focus(false);
                        cx.notify();
                        return;
                    }
                    "up" if !primary_mod && !ks.modifiers.alt => {
                        self.state.step_focused_message(-1);
                        cx.notify();
                        return;
                    }
                    "down" if !primary_mod && !ks.modifiers.alt => {
                        self.state.step_focused_message(1);
                        cx.notify();
                        return;
                    }
                    "enter" | "space" if !event.is_held && !primary_mod && !ks.modifiers.alt => {
                        match focused.action {
                            crate::state::MessageActionKind::ToggleWork => {
                                self.state.toggle_work(focused.block_idx);
                                cx.notify();
                            }
                            crate::state::MessageActionKind::Link(n) => {
                                if let Some(url) =
                                    self.state.message_links(focused.block_idx).get(n)
                                {
                                    self.open_chat_link(url, cx);
                                }
                            }
                            crate::state::MessageActionKind::CopyLink(n) => {
                                if let Some(url) =
                                    self.state.message_links(focused.block_idx).get(n)
                                {
                                    self.copy_link(url.clone(), cx);
                                }
                            }
                            crate::state::MessageActionKind::CopyCode(n) => {
                                if let Some(code) = self
                                    .state
                                    .message_code_blocks(focused.block_idx)
                                    .into_iter()
                                    .nth(n)
                                {
                                    let block = chat::code_ref(focused.block_idx, n, code);
                                    self.copy_code(block, cx);
                                }
                            }
                            crate::state::MessageActionKind::Copy => {
                                self.copy_message_at(focused.block_idx, cx);
                            }
                            crate::state::MessageActionKind::OpenInSideChat => {
                                let seq = self
                                    .state
                                    .block_seqs
                                    .get(focused.block_idx)
                                    .copied()
                                    .unwrap_or(0);
                                let text = self
                                    .state
                                    .copyable_message_text(focused.block_idx)
                                    .map(str::to_string);
                                self.state.open_side_from_message(seq, text);
                                self.state.clear_message_action_focus();
                                cx.notify();
                            }
                        }
                        return;
                    }
                    k if k.eq_ignore_ascii_case("c")
                        && !ks.modifiers.alt
                        && focused.action != crate::state::MessageActionKind::ToggleWork =>
                    {
                        self.copy_message_at(focused.block_idx, cx);
                        return;
                    }
                    "escape" => {
                        self.state.clear_message_action_focus();
                        cx.notify();
                        return;
                    }
                    _ => {}
                }
            }
            self.state.clear_message_action_focus();
            target = KeyTarget::Composer;
        }

        if target == KeyTarget::Conversation {
            if self.handle_conversation_key(event, cx) {
                return;
            }
            // Any other key is for the composer again.
            self.state.focus_composer();
            target = KeyTarget::Composer;
            cx.notify();
        }

        if key == "escape"
            && target == KeyTarget::Composer
            && !event.is_held
            && !menu_was_open
            && !self.state.slash_open
            && self.state.mention_suggestions.is_empty()
            && self.state.streaming
        {
            self.stop_turn(cx);
            return;
        }

        if target == KeyTarget::Composer && primary_mod {
            if !self.state.is_launchpad() && matches!(key, "home" | "end") {
                let movement = if key == "home" {
                    Movement::First
                } else {
                    Movement::Last
                };
                self.scroll_chat_by(movement);
                cx.notify();
                return;
            }
            if key.eq_ignore_ascii_case("a") {
                let len = self.state.composer_text.len();
                self.state.composer_selection = (len > 0).then_some((0, len));
                cx.notify();
                return;
            }
            if key.eq_ignore_ascii_case("c") {
                if let Some(range) = self.composer_selected_range() {
                    let selected = self.state.composer_text[range].to_string();
                    cx.write_to_clipboard(ClipboardItem::new_string(selected));
                    return;
                }
                if self.state.right_pane_open
                    && self.state.right_pane.visible_tab() == Some(RightPaneTab::Diffs)
                    && let Some(selected) =
                        self.state.right_pane.active_diffs().selected_diff_text()
                {
                    cx.write_to_clipboard(ClipboardItem::new_string(selected));
                    return;
                }
            }
            if key.eq_ignore_ascii_case("x")
                && let Some(range) = self.composer_selected_range()
            {
                let selected = self.state.composer_text[range].to_string();
                cx.write_to_clipboard(ClipboardItem::new_string(selected));
                self.replace_composer_selection("");
                cx.notify();
                return;
            }
        }

        if key.eq_ignore_ascii_case("v") && primary_mod {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                let multi_line = matches!(target, KeyTarget::Composer | KeyTarget::SideChat);
                let text = if multi_line {
                    text
                } else {
                    sanitize_single_line(&text)
                };
                if target == KeyTarget::Composer {
                    self.insert_composer_text(&text);
                    cx.notify();
                    return;
                }
                self.edit_text(target, cx, |input| input.push_str(&text));
            }
            return;
        }
        let is_ime = ks
            .key_char
            .as_deref()
            .is_some_and(|c| !c.is_empty() && !matches!(c, "\r" | "\n"));
        if self.handle_target_key(
            target,
            key,
            shift,
            primary_mod,
            ks.modifiers.alt,
            is_ime,
            event.is_held,
            cx,
        ) {
            return;
        }
        if key == "escape" && self.state.handle_context_ring_escape() {
            cx.notify();
            return;
        }
        if key == "tab"
            && target == KeyTarget::Composer
            && !primary_mod
            && !ks.modifiers.alt
            && !self.state.slash_open
            && self.state.mention_suggestions.is_empty()
        {
            if !self.state.is_launchpad() && self.state.step_message_action_focus(shift) {
                cx.notify();
                return;
            }
            if !shift {
                self.context_ring_focus.focus(window);
                self.state.set_context_ring_focused(true);
                cx.notify();
                return;
            }
            if !self.state.is_launchpad() && self.review_takes_tab() {
                window.focus_next();
                self.sync_review_list_focus_entry(window, true);
                cx.notify();
                return;
            }
        }
        match key {
            "escape" => {
                // With nothing to close, Escape leaves the composer for the conversation.
                let nothing_open = target == KeyTarget::Composer
                    && !menu_was_open
                    && self.composer_selected_range().is_none()
                    && self.state.mention_suggestions.is_empty()
                    && !self.state.slash_open;
                self.state.composer_selection = None;
                self.composer_selecting = false;
                self.state.focus_composer();
                self.state.mention_suggestions.clear();
                self.state.slash_open = false;
                if nothing_open {
                    self.state.focus_conversation();
                }
                cx.notify();
            }
            "backspace" => {
                if target == KeyTarget::Composer {
                    self.backspace_composer();
                    cx.notify();
                    return;
                }
                self.edit_text(target, cx, |input| {
                    input.pop();
                });
            }
            "delete" => {
                if target == KeyTarget::Composer {
                    self.delete_composer();
                    cx.notify();
                }
            }
            "enter" | "tab" => {}
            "space" if !primary_mod => {
                if target == KeyTarget::Composer {
                    self.insert_composer_text(" ");
                    cx.notify();
                    return;
                }
                self.edit_text(target, cx, |input| input.push(' '));
            }
            _ => {
                if let Some(text) = ks.key_char.as_deref()
                    && !primary_mod
                {
                    if target == KeyTarget::Composer {
                        self.insert_composer_text(text);
                        cx.notify();
                        return;
                    }
                    self.edit_text(target, cx, |input| input.push_str(text));
                }
            }
        }
    }

    /// Keys while the conversation has them. Returns `false` for keys that are for the
    /// composer.
    fn handle_conversation_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let ks = &event.keystroke;
        let key = ks.key.as_str();
        let modifiers = ks.modifiers;
        let plain = !modifiers.control && !modifiers.alt && !modifiers.platform;
        let movement = if modifiers.platform {
            None
        } else {
            self.state
                .movement(key, modifiers.control, modifiers.alt, modifiers.shift)
        };
        let movement = movement.or(match key {
            "down" if plain => Some(Movement::Down),
            "up" if plain => Some(Movement::Up),
            "pagedown" if plain => Some(Movement::PageDown),
            "pageup" if plain => Some(Movement::PageUp),
            "home" if plain => Some(Movement::First),
            "end" if plain => Some(Movement::Last),
            _ => None,
        });
        if let Some(movement) = movement {
            self.scroll_chat_by(movement);
        } else if key == "t" && plain {
            self.state.toggle_latest_thinking();
        } else if key == "space" && plain {
            // Toggle the latest collapsible tool group or thinking row when browsing by keyboard.
            if let Some(idx) = self.state.blocks.iter().rposition(|b| match b {
                crate::state::ChatBlock::ToolGroup(_) => true,
                crate::state::ChatBlock::Assistant { thinking, .. } => !thinking.trim().is_empty(),
                _ => false,
            }) {
                // Work behind a closed row comes into view first.
                if !self.state.reveal_work(idx) {
                    match self.state.blocks.get(idx) {
                        Some(crate::state::ChatBlock::ToolGroup(_)) => {
                            self.state.toggle_tool_group(idx);
                        }
                        Some(crate::state::ChatBlock::Assistant { .. }) => {
                            self.state.toggle_thinking(idx);
                        }
                        _ => {}
                    }
                }
            }
        } else if key == "tab" && plain {
            if !self.state.step_message_action_focus(modifiers.shift) {
                self.state.focus_composer();
            }
        } else if matches!(key, "escape" | "enter") {
            // Only back to the composer: Enter must not send what waits there.
            if key == "escape" {
                self.state.clear_source_reveal();
            }
            self.state.focus_composer();
        } else {
            return false;
        }
        cx.notify();
        true
    }

    pub(crate) fn copy_message_at(&mut self, block_idx: usize, cx: &mut Context<Self>) {
        let Some(text) = self
            .state
            .copyable_message_text(block_idx)
            .map(str::to_string)
        else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        let generation = self.state.mark_message_copied(block_idx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(1600))
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.state.clear_copied_message_if(generation) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Returns `false` for keys that are not for the shell.
    fn handle_terminal_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let ks = &event.keystroke;
        let key = ks.key.as_str();
        // Always possible, also without a session.
        if key.eq_ignore_ascii_case(LEAVE_TERMINAL_KEY) {
            self.state.focus_composer();
            cx.notify();
            return true;
        }
        let paste = key.eq_ignore_ascii_case("v")
            && ((ks.modifiers.control && ks.modifiers.shift) || ks.modifiers.platform);
        if ks.modifiers.platform && !paste {
            return false;
        }
        let Some(session_id) = self.state.active_terminal_session_key() else {
            return true;
        };
        let modes = self
            .state
            .active_terminal()
            .map(|screen| screen.input_modes())
            .unwrap_or_default();
        if paste {
            if let Some(screen) = self.state.active_terminal_mut() {
                screen.scroll_to_bottom();
            }
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                let bracketed = self
                    .state
                    .active_terminal()
                    .is_some_and(|screen| screen.bracketed_paste());
                self.send(build_terminal_paste_command(&session_id, &text, bracketed));
            }
            return true;
        }
        let modifiers = TerminalModifiers {
            ctrl: ks.modifiers.control,
            alt: ks.modifiers.alt,
            shift: ks.modifiers.shift,
        };
        if let TerminalKeyDecision::Send(command) =
            route_terminal_key(key, modifiers, ks.key_char.as_deref(), &session_id, modes)
        {
            // Typing returns to the prompt, also after reading scrollback.
            if let Some(screen) = self.state.active_terminal_mut() {
                screen.scroll_to_bottom();
            }
            self.send(command);
            cx.notify();
        }
        true
    }

    /// Shortcuts with Ctrl or Cmd that work in every input except the terminal.
    fn handle_global_shortcut(&mut self, key: &str, shift: bool, cx: &mut Context<Self>) -> bool {
        let Some(action) = self.state.shortcuts.action_for(key, shift) else {
            return false;
        };
        match action {
            ShortcutAction::Settings => self.toggle_settings(cx),
            ShortcutAction::Palette => self.toggle_palette(cx),
            ShortcutAction::NewSession => {
                let _ = self.state.dismiss_tool_chooser(false);
                self.close_palette(cx);
                self.create_new_session(cx);
            }
            ShortcutAction::FocusMode => self.toggle_focus_mode(cx),
            ShortcutAction::LeftPane => self.toggle_left_pane(cx),
            ShortcutAction::RightPane => self.toggle_right_pane(cx),
        }
        true
    }

    /// Keys with a meaning of their own in `target`.
    #[allow(clippy::too_many_arguments)]
    fn handle_target_key(
        &mut self,
        target: KeyTarget,
        key: &str,
        shift: bool,
        primary_mod: bool,
        alt: bool,
        is_ime: bool,
        is_held: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let send_shortcut = self.state.settings.parsed_config.desktop.send_shortcut;
        match (target, key) {
            (KeyTarget::Palette, "escape") => self.close_palette(cx),
            (KeyTarget::Palette, "down") => self.state.palette.move_down(),
            (KeyTarget::Palette, "up") => self.state.palette.move_up(),
            (KeyTarget::Palette, "pageup") => self.state.palette.move_page_up(8),
            (KeyTarget::Palette, "pagedown") => self.state.palette.move_page_down(8),
            (KeyTarget::Palette, "enter") => {
                if let Some(action) = self.state.palette.confirm() {
                    self.pending_file_query = None;
                    self.reset_palette_scroll();
                    self.dispatch_palette_action(action, cx);
                }
            }
            (KeyTarget::Search, "down") => {
                let last = self.state.search_results.len().saturating_sub(1);
                self.state.search_selected = (self.state.search_selected + 1).min(last);
            }
            (KeyTarget::Search, "up") => {
                self.state.search_selected = self.state.search_selected.saturating_sub(1);
            }
            (KeyTarget::Search, "enter") => {
                if let Some(item) = self.state.search_results.get(self.state.search_selected) {
                    let session_id = item.session_id.clone();
                    self.switch_to_session(session_id, cx);
                }
            }
            (KeyTarget::ThreadFilter, "escape") => {
                self.state.left_pane.thread_filter.clear();
                self.state.focus_composer();
            }
            (KeyTarget::ThreadRename, "escape") => {
                self.state.left_pane.cancel_rename();
                self.state.titlebar_renaming = false;
                self.state.focus_composer();
            }
            (KeyTarget::ThreadRename, "enter") => {
                self.commit_thread_rename(cx);
                return true;
            }
            (KeyTarget::ProjectRename, "escape") => {
                self.state.left_pane.cancel_project_rename();
                self.state.focus_composer();
            }
            (KeyTarget::ProjectRename, "enter") => {
                self.state.left_pane.commit_project_rename();
                self.state.focus_composer();
            }
            (KeyTarget::LinkPrInput, "escape") => {
                self.state.close_link_pr();
            }
            (KeyTarget::LinkPrInput, "enter") => {
                if let Some(cmd) = self.state.confirm_link_pr() {
                    self.send(cmd);
                }
            }
            (KeyTarget::SideChat, "enter") => {
                match crate::actions::classify_composer_enter(
                    send_shortcut,
                    shift,
                    primary_mod,
                    alt,
                    is_ime,
                    is_held,
                ) {
                    crate::actions::ComposerEnterAction::Submit => self.submit_side_chat(cx),
                    crate::actions::ComposerEnterAction::Newline => {
                        self.edit_text(target, cx, |input| input.push('\n'));
                    }
                    crate::actions::ComposerEnterAction::Ignore => {}
                }
            }
            (KeyTarget::Composer, "enter") if shift => {
                self.insert_composer_text("\n");
            }
            (KeyTarget::Composer, "left") => self.move_composer_caret(CursorStep::Left, shift),
            (KeyTarget::Composer, "right") => self.move_composer_caret(CursorStep::Right, shift),
            (KeyTarget::Composer, "up") if self.state.mention_suggestions.is_empty() => {
                self.move_composer_caret(CursorStep::Up, shift);
            }
            (KeyTarget::Composer, "down") if self.state.mention_suggestions.is_empty() => {
                self.move_composer_caret(CursorStep::Down, shift);
            }
            (KeyTarget::Composer, "home") => self.move_composer_caret(CursorStep::LineStart, shift),
            (KeyTarget::Composer, "end") => self.move_composer_caret(CursorStep::LineEnd, shift),
            (KeyTarget::Composer, "pageup") if !shift && !self.state.is_launchpad() => {
                self.scroll_chat_by(Movement::PageUp);
            }
            (KeyTarget::Composer, "pagedown") if !shift && !self.state.is_launchpad() => {
                self.scroll_chat_by(Movement::PageDown);
            }
            (KeyTarget::Composer, "down" | "up" | "tab" | "enter")
                if !self.state.mention_suggestions.is_empty() =>
            {
                let last = self.state.mention_suggestions.len() - 1;
                let selected = self.state.mention_selected.min(last);
                match key {
                    "down" => self.state.mention_selected = (selected + 1).min(last),
                    "up" => self.state.mention_selected = selected.saturating_sub(1),
                    _ => {
                        let insert = self.state.mention_suggestions[selected].insert_text.clone();
                        if self.state.accept_mention(&insert) {
                            let len = self.state.composer_text.len();
                            self.state.composer_selection = Some((len, len));
                            self.composer_reveal_caret = true;
                        }
                    }
                }
            }
            (KeyTarget::Composer, "enter") => {
                match crate::actions::classify_composer_enter(
                    send_shortcut,
                    shift,
                    primary_mod,
                    alt,
                    is_ime,
                    is_held,
                ) {
                    crate::actions::ComposerEnterAction::Submit => self.submit_composer(cx),
                    crate::actions::ComposerEnterAction::Newline => {
                        self.insert_composer_text("\n");
                    }
                    crate::actions::ComposerEnterAction::Ignore => {}
                }
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    fn scroll_chat_by(&mut self, movement: Movement) {
        self.state.highlighted_source_seq = None;
        self.state.highlighted_source_at = None;
        let to_end = matches!(movement, Movement::Last);
        let upward = matches!(movement, Movement::Up | Movement::PageUp | Movement::First);
        if to_end {
            self.state.chat_scroll_state.pin_to_bottom();
            self.chat_scroll.scroll_to_bottom();
        } else {
            scroll_by(&self.chat_scroll, movement);
            let off = self.chat_scroll.offset();
            let max = self.chat_scroll.max_offset();
            self.state.chat_scroll_state.apply_keyboard_scroll(
                f32::from(off.y),
                f32::from(max.height),
                upward,
                false,
            );
            if self.state.chat_scroll_state.pinned_to_bottom {
                self.chat_scroll.scroll_to_bottom();
            }
        }
    }
}

fn scroll_by(handle: &ScrollHandle, movement: Movement) {
    let offset = handle.offset();
    let y = scrolled(
        f32::from(offset.y),
        f32::from(handle.max_offset().height),
        f32::from(handle.bounds().size.height),
        movement,
    );
    handle.set_offset(gpui::point(offset.x, px(y)));
}

impl Render for ZealGuiApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_system_dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        self.state.set_system_dark(is_system_dark);
        // Every change of what is visible ends here.
        self.sync_browser_watch();
        self.sync_browser_picture(window, cx);

        if self.state.surface_style != self.last_applied_surface
            || self.state.theme_mode != self.last_applied_theme_mode
            || self.state.appearance.window_opacity != self.last_applied_window_opacity
        {
            self.last_applied_surface = self.state.surface_style;
            self.last_applied_theme_mode = self.state.theme_mode;
            self.last_applied_window_opacity = self.state.appearance.window_opacity;
            crate::backdrop::apply_window_backdrop(
                window,
                self.state.surface_style,
                self.state.appearance.window_opacity,
                self.state.theme_mode,
            );
        }

        let target_rem = self.state.appearance.rem_size_px();
        if (target_rem - self.last_applied_rem_size).abs() > 0.01 {
            self.last_applied_rem_size = target_rem;
            window.set_rem_size(px(target_rem));
        }

        let now = Instant::now();
        let reduced_motion = self.state.appearance.reduced_motion;
        self.caret_visible = caret_is_visible(self.last_caret_activity, now, reduced_motion);
        self.left_pane_anim.set_target_at(
            if self.state.left_pane_open { 1.0 } else { 0.0 },
            now,
            reduced_motion,
        );
        self.right_pane_anim.set_target_at(
            if self.state.right_pane_open { 1.0 } else { 0.0 },
            now,
            reduced_motion,
        );
        self.context_gauge_anim.set_target_at(
            self.state.context_gauge.fill_fraction(),
            now,
            reduced_motion,
        );
        let left_progress = self.left_pane_anim.value_at(now);
        let right_progress = self.right_pane_anim.value_at(now);
        self.context_ring_fill = self.context_gauge_anim.value_at(now);

        let active_spec = self.picker_spec();
        let active_reasoning = self.picker_reasoning();
        let target_thumb_frac = if let (Some(lvl), stops) =
            (active_reasoning, &active_spec.supported_reasoning)
            && stops.len() >= 2
        {
            let idx = stops.iter().position(|&s| s == lvl).unwrap_or(0);
            stop_fraction(idx, stops.len())
        } else {
            0.0
        };
        if let Some(drag_frac) = self.reasoning_drag_fraction {
            self.reasoning_thumb_fraction = drag_frac;
            self.reasoning_thumb_anim
                .set_target_at(drag_frac, now, true);
        } else {
            self.reasoning_thumb_anim
                .set_target_at(target_thumb_frac, now, reduced_motion);
            self.reasoning_thumb_fraction = self.reasoning_thumb_anim.value_at(now);
        }

        let any_model_menu_open = self.state.model_menu_open || self.side_model_menu_tab.is_some();
        if !any_model_menu_open {
            self.state.model_search_query.clear();
            self.model_picker_selected = 0;
            self.model_picker_notice = None;
            self.reasoning_dragging = false;
            self.reasoning_drag_fraction = None;
            self.reasoning_drag_preview_level = None;
            self.reasoning_hover_stop = None;
            self.model_selected_provider = None;
        }

        let display_intensity = self
            .reasoning_drag_preview_level
            .or(active_reasoning)
            .map_or(0.0, ReasoningLevel::thermal_intensity);
        let wave_active = any_model_menu_open
            && !reduced_motion
            && active_spec.supported_reasoning.len() >= 2
            && display_intensity > 0.05;
        if wave_active {
            let elapsed = now
                .saturating_duration_since(self.reasoning_wave_epoch)
                .as_secs_f32();
            self.reasoning_wave_phase = (elapsed / THERMAL_SHIMMER_PERIOD_SECS).rem_euclid(1.0);
        } else {
            self.reasoning_wave_phase = 0.0;
        }

        // Update smooth expand/collapse animations for every visible project.
        let mut any_project_anim = false;
        let grouped_keys: Vec<String> = self
            .state
            .left_pane
            .unpinned_sessions_by_workspace(&self.state.sessions)
            .into_iter()
            .map(|(ws, _)| ws.replace('\\', "/").to_lowercase())
            .collect();
        self.project_expand_values.clear();
        for key in grouped_keys {
            let collapsed = self.state.left_pane.collapsed_projects.contains(&key);
            let target = if collapsed { 0.0 } else { 1.0 };
            let anim = self
                .project_expand_anims
                .entry(key.clone())
                .or_insert_with(|| SmoothValue::new(target, PANE_SLIDE_DURATION));
            anim.set_target_at(target, now, reduced_motion);
            let val = anim.value_at(now);
            if anim.is_animating(now) {
                any_project_anim = true;
            }
            anim.settle_if_done(now);
            self.project_expand_values.insert(key, val);
        }
        let archived_target = if self.state.left_pane.show_archived {
            1.0
        } else {
            0.0
        };
        self.archived_expand_anim
            .set_target_at(archived_target, now, reduced_motion);
        self.archived_expand_value = self.archived_expand_anim.value_at(now);
        if self.archived_expand_anim.is_animating(now) {
            any_project_anim = true;
        }
        self.archived_expand_anim.settle_if_done(now);

        let tokens = self.state.resolved_theme_tokens();
        let vp = window.viewport_size();
        self.last_viewport_height = f32::from(vp.height);
        let left_visible = left_progress > 0.005;
        let right_visible = right_progress > 0.005;
        let (full_left_w, full_right_w) = compute_pane_widths_with_overrides(
            f32::from(vp.width),
            left_visible,
            right_visible,
            self.left_pane_width_override,
            self.right_pane_width_override,
        );
        let rendered_left_w = (full_left_w * left_progress).round();
        let rendered_right_w = (full_right_w * right_progress).round();
        let chat_left_offset_px = if left_visible {
            rendered_left_w + 8.0
        } else {
            8.0
        };
        let titlebar_h = if self.state.appearance.density.is_compact() {
            34.0
        } else {
            38.0
        };
        let pane_handles =
            if left_visible { 8.0 } else { 0.0 } + if right_visible { 8.0 } else { 0.0 };
        let outer_h_pad = if left_visible { 8.0 } else { 16.0 };
        let conversation_w =
            (f32::from(vp.width) - rendered_left_w - rendered_right_w - pane_handles - outer_h_pad)
                .max(0.0);
        let conversation_h = (f32::from(vp.height) - titlebar_h - 8.0).max(0.0);
        self.state.activity.sync_constraints(
            conversation_w,
            conversation_h,
            !self.state.pending_approvals.is_empty(),
        );
        self.activity_anim.set_target_at(
            if self.state.activity.is_expanded() {
                1.0
            } else {
                0.0
            },
            now,
            reduced_motion,
        );
        let activity_progress = self.activity_anim.value_at(now);
        self.tool_chooser_anim.set_target_at(
            if self.state.right_pane.tool_chooser.open {
                1.0
            } else {
                0.0
            },
            now,
            reduced_motion,
        );
        let tool_chooser_progress = self.tool_chooser_anim.value_at(now);
        let tool_chooser_layout = if self.state.right_pane.tool_chooser.open {
            let anchor = self.state.right_pane.tool_chooser.anchor;
            let bounds_opt = match anchor {
                Some(crate::right_pane::ToolChooserAnchor::RightPanePlusButton) => {
                    *self.right_pane_plus_bounds.borrow()
                }
                _ => *self.right_pane_trigger_bounds.borrow(),
            };
            let anchor_rect = bounds_opt.map(|b| {
                (
                    f32::from(b.left()),
                    f32::from(b.top()),
                    f32::from(b.right()),
                    f32::from(b.bottom()),
                )
            });
            let show_controls = !cfg!(target_os = "macos")
                && (cfg!(target_os = "windows")
                    || matches!(
                        window.window_decorations(),
                        gpui::Decorations::Client { .. }
                    ));
            let layout = crate::right_pane::compute_tool_chooser_layout(
                anchor_rect,
                f32::from(vp.width),
                f32::from(vp.height),
                titlebar_h,
                show_controls,
                self.state.appearance.density.is_compact(),
            );
            let show_badges =
                anchor == Some(crate::right_pane::ToolChooserAnchor::RightPanePlusButton);
            self.last_tool_chooser_layout = Some((layout, show_badges));
            Some((layout, show_badges))
        } else if tool_chooser_progress > 0.005 {
            self.last_tool_chooser_layout
        } else {
            self.last_tool_chooser_layout = None;
            None
        };
        let onboarding_dialog_target =
            if self.state.setup.open && self.state.setup.step != SetupStep::Welcome {
                1.0
            } else {
                0.0
            };
        self.onboarding_anim
            .set_target_at(onboarding_dialog_target, now, reduced_motion);
        self.onboarding_progress_val = self.onboarding_anim.value_at(now);

        self.main_composer_dock_progress = self.state.main_composer_dock.progress_at(now);
        self.side_composer_dock_progress.clear();
        for tab in &self.state.right_pane.tab_entries {
            if tab.kind == RightPaneTab::SideChat {
                let p = self.state.side_composer_dock(tab.id).progress_at(now);
                self.side_composer_dock_progress.insert(tab.id, p);
            }
        }
        let composer_dock_animating = self.state.tick_composer_docks(now);

        let source_highlight_animating = self.state.highlighted_source_seq.is_some()
            && !reduced_motion
            && self
                .state
                .highlighted_source_at
                .is_some_and(|t| t.elapsed() < crate::state::SOURCE_HIGHLIGHT_DURATION);
        if self.state.highlighted_source_seq.is_some()
            && !reduced_motion
            && !source_highlight_animating
        {
            self.state.highlighted_source_seq = None;
            self.state.highlighted_source_at = None;
        }
        self.sync_settings_fade(now, reduced_motion);
        let any_animating = self.left_pane_anim.is_animating(now)
            || self.right_pane_anim.is_animating(now)
            || self.activity_anim.is_animating(now)
            || self.tool_chooser_anim.is_animating(now)
            || self.onboarding_anim.is_animating(now)
            || self.context_gauge_anim.is_animating(now)
            || self.reasoning_thumb_anim.is_animating(now)
            || self.settings_fade.is_animating(now)
            || composer_dock_animating
            || wave_active
            || any_project_anim
            || source_highlight_animating;
        self.left_pane_anim.settle_if_done(now);
        self.right_pane_anim.settle_if_done(now);
        self.activity_anim.settle_if_done(now);
        self.tool_chooser_anim.settle_if_done(now);
        self.onboarding_anim.settle_if_done(now);
        self.context_gauge_anim.settle_if_done(now);
        self.reasoning_thumb_anim.settle_if_done(now);
        if self.state.advance_reply_reveal(now) || any_animating {
            window.request_animation_frame();
        }
        if self
            .state
            .turn_timing
            .is_some_and(|t| t.first_text.is_some() && t.painted.is_none())
        {
            cx.on_next_frame(window, |app, _window, _cx| {
                if app.state.mark_turn_painted() {
                    app.log_turn_timing();
                }
            });
        }
        let is_resizing = self.resizing_pane.is_some();
        let resizing_left = self.resizing_pane == Some(PaneResizeSide::Left);
        let resizing_right = self.resizing_pane == Some(PaneResizeSide::Right);

        let text_system = window.text_system();
        let mono_family = self.state.appearance.mono_font_family();
        let mono = text_system.resolve_font(&font(mono_family));
        let mono_size = px(self.state.appearance.mono_px());
        if let Ok(width) = text_system.ch_advance(mono, mono_size) {
            self.code_cell_width = f32::from(width).max(1.0);
        }

        let vp = window.viewport_size();
        let vp_w = f32::from(vp.width);
        let vp_h = f32::from(vp.height);
        let center_w = (vp_w - rendered_left_w - rendered_right_w).max(0.0);
        let card_inner_w = (center_w.min(720.0) - 80.0).max(0.0);
        let inline_cols = if card_inner_w >= 48.0 {
            (card_inner_w / self.code_cell_width).floor() as usize
        } else {
            0
        };
        let max_inline_lines = if vp_h < 360.0 {
            0
        } else if vp_h < 520.0 {
            8
        } else {
            12
        };
        self.state.sync_permission_inline_viewport(
            inline_cols,
            max_inline_lines,
            (vp_w.round().max(0.0) as u32, vp_h.round().max(0.0) as u32),
        );
        if self.state.permission_review_open {
            let modal_inner_w = (vp_w.min(720.0) - 80.0).max(0.0);
            let modal_cols = if modal_inner_w >= 48.0 {
                (modal_inner_w / self.code_cell_width).floor() as usize
            } else {
                0
            };
            self.state.last_permission_modal_cols = modal_cols;
            if self.state.consume_permission_modal_layout_dirty() {
                // Reset scroll handle so stale bounds/offsets from a prior request or
                // viewport size cannot bypass scroll gating; request a post-layout frame
                // so non-scrollable requests unlock once GPUI computes fresh bounds.
                self.permission_scroll = ScrollHandle::new();
                window.request_animation_frame();
                cx.notify();
            } else {
                self.state.mark_permission_modal_viewport(
                    modal_cols,
                    f32::from(self.permission_scroll.bounds().size.height),
                    f32::from(self.permission_scroll.offset().y),
                    f32::from(self.permission_scroll.max_offset().height),
                );
            }
        }

        let ui_font_family = self.state.appearance.ui_font_family();
        if cx.try_global::<ActiveTooltipFont>().map(|g| g.0) != Some(ui_font_family) {
            cx.set_global(ActiveTooltipFont(ui_font_family));
        }
        if !self.state.setup.resolving {
            let welcome = self.state.setup.open
                && self.state.setup.step == SetupStep::Welcome
                && self.state.pending_approvals.is_empty()
                && !self.state.setup.manual_reopen
                && self.state.disconnected.is_none();
            if self
                .intro
                .frame(now, welcome, reduced_motion, vp_w, vp_h)
                .is_some()
            {
                window.request_animation_frame();
            }
        }
        if (self.state.setup.open || self.state.setup.resolving)
            && self.state.pending_approvals.is_empty()
        {
            return div()
                .id("zeal-root")
                .when_some(ui_font_family, |el, family| el.font_family(family))
                .relative()
                .size_full()
                .bg(ThemeTokens::color(tokens.surface_canvas))
                .track_focus(&self.focus_handle)
                .on_key_down(cx.listener(Self::handle_key_down))
                .child(onboarding::render_onboarding(self, &tokens, cx))
                .into_any_element();
        }
        let settings_open = self.state.settings.open;
        let settings_opacity = self.settings_fade.value_at(now).clamp(0.0, 1.0);
        let settings_exiting = !settings_open && settings_opacity > 0.005;
        let settings_entering = settings_open && settings_opacity < 0.999;

        if !settings_open && self.pending_settings_focus_restore {
            self.pending_settings_focus_restore = false;
            if self.state.pending_confirmation.is_none()
                && !self.state.setup.open
                && !self.state.new_project_modal.open
                && !self.state.connections.open
                && !self.state.palette.is_open()
            {
                self.focus_handle.focus(window);
            }
        }

        if settings_open {
            let settings = &self.state.settings;
            let searching = !settings.section_search.trim().is_empty();
            let index = if searching || settings.focus == SettingsFocus::SectionSearch {
                settings.search_index
            } else {
                settings.section.index()
            };
            let position = (settings.section, index, searching);
            if self.settings_nav_position != Some(position) {
                if let Some(child_index) = crate::settings_model::nav_scroll_child_index(
                    &settings.section_search,
                    settings.section,
                    settings.focus,
                    settings.search_index,
                    settings.raw_editor_open,
                ) {
                    self.settings_nav.scroll_to_item(child_index);
                    self.settings_nav_position = Some(position);
                } else {
                    self.settings_nav_position = None;
                }
            }
            if !settings.raw_editor_open && self.page_scroll().bounds().size.height == px(0.) {
                self.settings_jump = self.settings_jump.or(settings.section.entry_row());
            }
            if let Some(title) = self.settings_jump.take() {
                let anchor = gpui::ScrollAnchor::for_handle(self.page_scroll().clone());
                anchor.scroll_to(window, cx);
                self.settings_target = Some((title, anchor));
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(1600))
                        .await;
                    let _ = this.update(cx, |app, cx| {
                        if app
                            .settings_target
                            .as_ref()
                            .is_some_and(|(label, _)| *label == title)
                        {
                            app.settings_target = None;
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            let settings_layer = div()
                .id("settings-layer")
                .flex()
                .flex_col()
                .size_full()
                .bg(ThemeTokens::color(tokens.surface_chrome))
                .text_color(ThemeTokens::color(tokens.text_primary))
                .when(settings_entering, |el| {
                    el.absolute().inset_0().occlude().opacity(settings_opacity)
                })
                .child(titlebar::render_titlebar(self, window, 0., &tokens, cx))
                .child(
                    div()
                        .id("settings-body")
                        .track_focus(&self.focus_handle)
                        .flex_1()
                        .min_h_0()
                        .child(settings::render_settings_workspace(
                            f32::from(vp.width),
                            self,
                            &tokens,
                            cx,
                        )),
                );
            let mut root = div()
                .id("zeal-root")
                .relative()
                .size_full()
                .when_some(ui_font_family, |el, family| el.font_family(family))
                .bg(ThemeTokens::color(tokens.surface_chrome))
                .text_color(ThemeTokens::color(tokens.text_primary))
                .on_key_down(cx.listener(Self::handle_key_down));
            if settings_entering {
                let body = self.render_workspace_body(
                    conversation_w,
                    conversation_h,
                    reduced_motion,
                    &tokens,
                    cx,
                );
                let underlay = self.render_workspace_chrome(
                    window,
                    chat_left_offset_px,
                    left_visible,
                    rendered_left_w,
                    left_progress,
                    right_visible,
                    rendered_right_w,
                    right_progress,
                    conversation_w,
                    conversation_h,
                    activity_progress,
                    resizing_left,
                    resizing_right,
                    reduced_motion,
                    body,
                    false,
                    &tokens,
                    cx,
                );
                root = root.child(underlay);
            }
            return root
                .child(settings_layer)
                .when_some(
                    palette_modal::render_new_project_modal(self, &tokens, cx),
                    |el, modal| el.child(modal),
                )
                .when_some(
                    connections::render_connections_modal(self, f32::from(vp.height), &tokens, cx),
                    |el, modal| el.child(modal),
                )
                .when_some(
                    permission_modal::render_permission_modal(self, &tokens, cx),
                    |el, modal| el.child(modal),
                )
                .when_some(
                    palette_modal::render_confirmation_modal(self, &tokens, cx),
                    |el, modal| el.child(modal),
                )
                .into_any_element();
        }
        self.settings_nav_position = None;
        self.settings_target = None;
        let outgoing_settings = settings_exiting
            .then(|| self.render_outgoing_settings_layer(f32::from(vp.width), window, &tokens, cx));
        let body =
            self.render_workspace_body(conversation_w, conversation_h, reduced_motion, &tokens, cx);
        let workspace_chrome = self.render_workspace_chrome(
            window,
            chat_left_offset_px,
            left_visible,
            rendered_left_w,
            left_progress,
            right_visible,
            rendered_right_w,
            right_progress,
            conversation_w,
            conversation_h,
            activity_progress,
            resizing_left,
            resizing_right,
            reduced_motion,
            body,
            true,
            &tokens,
            cx,
        );

        div()
            .id("zeal-root")
            .when_some(ui_font_family, |el, family| el.font_family(family))
            .relative()
            .when(is_resizing, |el| el.cursor(CursorStyle::ResizeColumn))
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, _ev: &MouseDownEvent, window, cx| {
                    let mut changed = false;
                    if app.context_ring_focus.is_focused(window) {
                        app.focus_handle.focus(window);
                        app.state.set_context_ring_focused(false);
                        changed = true;
                    }
                    if app.state.titlebar_renaming {
                        app.commit_thread_rename(cx);
                    }
                    if app.state.autonomy_menu_open {
                        app.state.autonomy_menu_open = false;
                        changed = true;
                    }
                    if app.state.account_menu_open {
                        app.state.account_menu_open = false;
                        changed = true;
                    }
                    if app.state.model_menu_open || app.side_model_menu_tab.is_some() {
                        app.dismiss_model_picker(false);
                        changed = true;
                    }
                    changed |= app.state.branch_picker.take().is_some();
                    if app.state.close_message_menu() {
                        changed = true;
                    }
                    if app.state.focused_message_action.is_some() {
                        app.state.clear_message_action_focus();
                        changed = true;
                    }
                    if app.state.right_pane.close_split_menu() {
                        changed = true;
                    }
                    if app.state.right_pane.close_tab_overflow() {
                        changed = true;
                    }
                    changed |= app.close_review_menus();
                    for diffs in app.state.right_pane.iter_diffs_mut() {
                        if diffs.branch.menu.take().is_some() {
                            changed = true;
                        }
                    }
                    if app.state.dismiss_transient_activity() {
                        changed = true;
                    }
                    if changed {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|app, ev: &MouseMoveEvent, window, cx| {
                if app.project_drag.is_some() {
                    if !ev.dragging() {
                        app.finish_project_drag(cx);
                    } else {
                        app.update_project_drag(ev.position.y, cx);
                    }
                    return;
                }
                if app.opacity_dragging {
                    if !ev.dragging() {
                        app.finish_opacity_drag(cx);
                    } else {
                        app.update_opacity_drag(ev.position.x, cx);
                    }
                    return;
                }
                if app.reasoning_dragging {
                    if !ev.dragging() {
                        app.finish_reasoning_drag(cx);
                    } else {
                        app.update_reasoning_drag(ev.position.x, cx);
                    }
                    return;
                }
                if app.composer_selecting {
                    if !ev.dragging() {
                        app.composer_selecting = false;
                    } else if let Some((anchor, _)) = app.state.composer_selection {
                        let head = app.composer_index_for_position(ev.position);
                        app.state.composer_selection = Some((anchor, head));
                        app.composer_reveal_caret = true;
                    }
                    cx.notify();
                    return;
                }
                let Some(side) = app.resizing_pane else {
                    return;
                };
                if !ev.dragging() {
                    app.resizing_pane = None;
                    cx.notify();
                    return;
                }
                let vp_w = f32::from(window.viewport_size().width);
                let (cur_left, cur_right) = compute_pane_widths_with_overrides(
                    vp_w,
                    app.state.left_pane_open,
                    app.state.right_pane_open,
                    app.left_pane_width_override,
                    app.right_pane_width_override,
                );
                let pointer_x = f32::from(ev.position.x);
                match side {
                    PaneResizeSide::Left => {
                        app.left_pane_width_override =
                            Some(clamp_dragged_left_width(pointer_x, vp_w, cur_right));
                    }
                    PaneResizeSide::Right => {
                        app.right_pane_width_override =
                            Some(clamp_dragged_right_width(pointer_x, vp_w, cur_left));
                    }
                    PaneResizeSide::RightSplit => {
                        if let (Some(l), Some(r)) = app.state.right_pane.current_visible_ids() {
                            let right_pane_left = vp_w - cur_right - 8.0;
                            let avail = (cur_right - crate::right_pane::SPLIT_GUTTER_PX).max(1.0);
                            let frac = (pointer_x - right_pane_left) / avail;
                            app.state
                                .right_pane
                                .set_pair_divider_fraction(l, r, frac, cur_right);
                        }
                    }
                    PaneResizeSide::FileExplorer => {
                        let right_pane_left = vp_w - cur_right - 8.0;
                        let desired = pointer_x - right_pane_left;
                        let max_w = (cur_right - 160.0).clamp(136.0, 360.0);
                        app.file_explorer_width_override = Some(desired.clamp(136.0, max_w));
                    }
                }
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|app, _ev, _w, cx| {
                    if app.project_drag.is_some() {
                        app.finish_project_drag(cx);
                    }
                    if app.opacity_dragging {
                        app.finish_opacity_drag(cx);
                    }
                    if app.reasoning_dragging {
                        app.finish_reasoning_drag(cx);
                    }
                    let mut changed = app.resizing_pane.take().is_some();
                    if app.composer_selecting {
                        app.composer_selecting = false;
                        changed = true;
                    }
                    if changed {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|app, _ev, _w, cx| {
                    if app.project_drag.is_some() {
                        app.finish_project_drag(cx);
                    }
                    if app.opacity_dragging {
                        app.finish_opacity_drag(cx);
                    }
                    if app.reasoning_dragging {
                        app.finish_reasoning_drag(cx);
                    }
                    let mut changed = app.resizing_pane.take().is_some();
                    if app.composer_selecting {
                        app.composer_selecting = false;
                        changed = true;
                    }
                    if changed {
                        cx.notify();
                    }
                }),
            )
            .flex()
            .flex_col()
            .size_full()
            .bg(ThemeTokens::color(tokens.surface_chrome))
            .text_color(ThemeTokens::color(tokens.text_primary))
            .when_some(outgoing_settings, |el, outgoing| el.child(outgoing))
            .child(workspace_chrome.when(settings_exiting, |el| {
                el.absolute()
                    .inset_0()
                    .occlude()
                    .opacity(1.0 - settings_opacity)
            }))
            .when_some(
                left_pane::render_thread_menu_overlay(
                    self,
                    f32::from(vp.width),
                    f32::from(vp.height),
                    &tokens,
                    cx,
                ),
                |el, menu| el.child(menu),
            )
            .when_some(
                left_pane::render_project_drag_ghost(self, &tokens),
                |el, ghost| el.child(ghost),
            )
            .when_some(
                left_pane::render_project_menu_overlay(
                    self,
                    f32::from(vp.width),
                    f32::from(vp.height),
                    &tokens,
                    cx,
                ),
                |el, menu| el.child(menu),
            )
            .when_some(
                tool_chooser_layout.and_then(|(layout, show_badges)| {
                    right_pane::render_right_tool_chooser(
                        self,
                        layout,
                        tool_chooser_progress,
                        show_badges,
                        &tokens,
                        cx,
                    )
                }),
                |el, chooser| el.child(chooser),
            )
            .when(self.state.palette.is_open(), |el| {
                palette_modal::sync_palette_scroll(&mut self.state.palette, &self.palette_scroll);
                el.child(palette_modal::render_palette_modal(
                    self,
                    &self.palette_scroll,
                    &tokens,
                    cx,
                ))
            })
            .when_some(
                palette_modal::render_new_project_modal(self, &tokens, cx),
                |el, modal| el.child(modal),
            )
            .when_some(
                connections::render_connections_modal(self, f32::from(vp.height), &tokens, cx),
                |el, modal| el.child(modal),
            )
            .when_some(
                permission_modal::render_permission_modal(self, &tokens, cx),
                |el, modal| el.child(modal),
            )
            .when_some(
                palette_modal::render_confirmation_modal(self, &tokens, cx),
                |el, modal| el.child(modal),
            )
            .into_any_element()
    }
}

impl ZealGuiApp {
    fn render_workspace_body(
        &mut self,
        conversation_w: f32,
        conversation_h: f32,
        reduced_motion: bool,
        tokens: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        if self.state.disconnected.is_none()
            && self.state.active_session_id.is_none()
            && self.state.awaiting_initial_workspace
            && !self.state.has_workspace()
        {
            div()
                .size_full()
                .flex()
                .justify_center()
                .items_center()
                .child(Loading::new(
                    "Loading workspace…",
                    74.,
                    tokens,
                    reduced_motion,
                ))
                .into_any_element()
        } else if !self.state.has_workspace() {
            launchpad::render_project_picker(self, tokens, cx).into_any_element()
        } else {
            chat::render_chat_canvas(self, conversation_w, conversation_h, tokens, cx)
                .into_any_element()
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_workspace_chrome(
        &mut self,
        window: &Window,
        chat_left_offset_px: f32,
        left_visible: bool,
        rendered_left_w: f32,
        left_progress: f32,
        right_visible: bool,
        rendered_right_w: f32,
        right_progress: f32,
        conversation_w: f32,
        conversation_h: f32,
        activity_progress: f32,
        resizing_left: bool,
        resizing_right: bool,
        reduced_motion: bool,
        body: gpui::AnyElement,
        track_focus: bool,
        tokens: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let vp = window.viewport_size();
        let (full_left_w, full_right_w) = compute_pane_widths_with_overrides(
            f32::from(vp.width),
            left_visible,
            right_visible,
            self.left_pane_width_override,
            self.right_pane_width_override,
        );
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(ThemeTokens::color(tokens.surface_chrome))
            .text_color(ThemeTokens::color(tokens.text_primary))
            .child(titlebar::render_titlebar(
                self,
                window,
                chat_left_offset_px,
                tokens,
                cx,
            ))
            .child(
                div()
                    .id("zeal-body")
                    .relative()
                    .when(track_focus, |el| el.track_focus(&self.focus_handle))
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_col()
                    .when_some(self.state.disconnected.clone(), |el, reason| {
                        let can_reconnect = !self.no_daemon && self.state.can_reconnect;
                        let reconnecting = self.state.reconnecting;
                        el.child(
                            div()
                                .mx_2()
                                .mb_1p5()
                                .rounded(px(radius::CONTROL))
                                .flex()
                                .items_center()
                                .justify_between()
                                .px_3()
                                .py_1p5()
                                .bg(ThemeTokens::color(tokens.surface_raised))
                                .border_1()
                                .border_color(ThemeTokens::color(tokens.border_subtle))
                                .text_xs()
                                .child(
                                    div()
                                        .text_color(ThemeTokens::color(tokens.danger))
                                        .child(self.state.shown(&sanitize_single_line(&reason))),
                                )
                                .when(reconnecting, |row| {
                                    row.child(Loading::new(
                                        "Reconnecting…",
                                        18.,
                                        tokens,
                                        reduced_motion,
                                    ))
                                })
                                .when(can_reconnect && !reconnecting, |row| {
                                    row.child(
                                        div()
                                            .id("reconnect-btn")
                                            .cursor_pointer()
                                            .px_2p5()
                                            .py_0p5()
                                            .rounded(px(radius::TRIGGER))
                                            .bg(ThemeTokens::color(tokens.accent))
                                            .text_color(ThemeTokens::color(tokens.surface_canvas))
                                            .child("Reconnect")
                                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                                app.reconnect_daemon(cx);
                                            })),
                                    )
                                }),
                        )
                    })
                    .when_some(self.state.update.clone(), |el, notice| {
                        el.child(
                            div()
                                .mx_2()
                                .mb_1p5()
                                .rounded(px(radius::CONTROL))
                                .flex()
                                .items_center()
                                .justify_between()
                                .px_3()
                                .py_1p5()
                                .bg(ThemeTokens::color(tokens.surface_raised))
                                .border_1()
                                .border_color(ThemeTokens::color(tokens.border_subtle))
                                .text_xs()
                                .child(
                                    div()
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .truncate()
                                        .child(
                                            self.state
                                                .shown(&sanitize_single_line(&notice.message)),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("dismiss-update")
                                        .cursor_pointer()
                                        .px_1p5()
                                        .flex()
                                        .items_center()
                                        .child(lucide_icon(Icon::X, 13.0, tokens.text_muted))
                                        .on_click(cx.listener(|app, _ev, _w, cx| {
                                            app.state.dismiss_update();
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
                            .pb_2()
                            .pr_2()
                            .when(!left_visible, |el| el.pl_2())
                            .flex()
                            .flex_row()
                            .when(left_visible && rendered_left_w > 0.0, |el| {
                                el.child(
                                    div()
                                        .w(px(rendered_left_w))
                                        .h_full()
                                        .flex_shrink_0()
                                        .overflow_hidden()
                                        .opacity(left_progress.clamp(0.0, 1.0))
                                        .flex()
                                        .justify_end()
                                        .child(left_pane::render_left_pane(
                                            self,
                                            full_left_w,
                                            f32::from(vp.height),
                                            tokens,
                                            cx,
                                        )),
                                )
                            })
                            .when(left_visible && rendered_left_w > 0.0, |el| {
                                let can_resize = self.state.left_pane_open && left_progress >= 0.95;
                                el.child(
                                    div()
                                        .id("left-pane-resize-handle")
                                        .group("left-resize")
                                        .when(can_resize, |h| h.cursor(CursorStyle::ResizeColumn))
                                        .w(px(8.0))
                                        .h_full()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .when(can_resize, |h| {
                                            h.on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|app, ev: &MouseDownEvent, _w, cx| {
                                                    if ev.click_count >= 2 {
                                                        app.left_pane_width_override = None;
                                                        app.resizing_pane = None;
                                                    } else {
                                                        app.resizing_pane =
                                                            Some(PaneResizeSide::Left);
                                                    }
                                                    cx.notify();
                                                }),
                                            )
                                        })
                                        .child(
                                            div()
                                                .w(px(2.0))
                                                .h(px(36.0))
                                                .rounded_full()
                                                .bg(ThemeTokens::color(if resizing_left {
                                                    tokens.border_focus
                                                } else {
                                                    tokens.surface_active_item
                                                }))
                                                .opacity(if resizing_left { 1.0 } else { 0.0 })
                                                .when(can_resize, |pill| {
                                                    pill.group_hover("left-resize", |s| {
                                                        s.opacity(1.0)
                                                    })
                                                }),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .relative()
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    .rounded(px(radius::PANE))
                                    .border_1()
                                    .border_color(ThemeTokens::color(tokens.border_hairline))
                                    .overflow_hidden()
                                    .bg(ThemeTokens::color(tokens.surface_canvas))
                                    .flex()
                                    .flex_col()
                                    .child(body)
                                    .when_some(
                                        activity::render_activity_popover(
                                            self,
                                            conversation_w,
                                            conversation_h,
                                            activity_progress,
                                            tokens,
                                            cx,
                                        ),
                                        |el, popover| el.child(popover),
                                    ),
                            )
                            .when(right_visible && rendered_right_w > 0.0, |el| {
                                let can_resize =
                                    self.state.right_pane_open && right_progress >= 0.95;
                                el.child(
                                    div()
                                        .id("right-pane-resize-handle")
                                        .group("right-resize")
                                        .when(can_resize, |h| h.cursor(CursorStyle::ResizeColumn))
                                        .w(px(8.0))
                                        .h_full()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .when(can_resize, |h| {
                                            h.on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|app, ev: &MouseDownEvent, _w, cx| {
                                                    if ev.click_count >= 2 {
                                                        app.right_pane_width_override = None;
                                                        app.resizing_pane = None;
                                                    } else {
                                                        app.resizing_pane =
                                                            Some(PaneResizeSide::Right);
                                                    }
                                                    cx.notify();
                                                }),
                                            )
                                        })
                                        .child(
                                            div()
                                                .w(px(2.0))
                                                .h(px(36.0))
                                                .rounded_full()
                                                .bg(ThemeTokens::color(if resizing_right {
                                                    tokens.border_focus
                                                } else {
                                                    tokens.surface_active_item
                                                }))
                                                .opacity(if resizing_right { 1.0 } else { 0.0 })
                                                .when(can_resize, |pill| {
                                                    pill.group_hover("right-resize", |s| {
                                                        s.opacity(1.0)
                                                    })
                                                }),
                                        ),
                                )
                            })
                            .when(right_visible && rendered_right_w > 0.0, |el| {
                                el.child(
                                    div()
                                        .w(px(rendered_right_w))
                                        .h_full()
                                        .flex_shrink_0()
                                        .rounded(px(radius::PANE))
                                        .border_1()
                                        .border_color(ThemeTokens::color(tokens.border_hairline))
                                        .overflow_hidden()
                                        .opacity(right_progress.clamp(0.0, 1.0))
                                        .flex()
                                        .justify_start()
                                        .child(right_pane::render_right_pane(
                                            self,
                                            full_right_w,
                                            tokens,
                                            cx,
                                        )),
                                )
                            }),
                    )
                    // Floating pill toast overlay (never shifts the workspace layout)
                    .when_some(self.state.status_message.clone(), |el, msg| {
                        let is_rejection = msg.starts_with("Rejected:");
                        el.child(
                            div()
                                .absolute()
                                .top(px(12.0))
                                .left_0()
                                .right_0()
                                .flex()
                                .justify_center()
                                .px_4()
                                .child(
                                    div()
                                        .occlude()
                                        .max_w(px(520.0))
                                        .px_3p5()
                                        .py_1p5()
                                        .rounded_full()
                                        .border_1()
                                        .border_color(ThemeTokens::color(tokens.border_subtle))
                                        .bg(ThemeTokens::color(tokens.popover_bg()))
                                        .shadow(vec![BoxShadow {
                                            color: rgba(0x0000_0038).into(),
                                            offset: point(px(0.0), px(6.0)),
                                            blur_radius: px(18.0),
                                            spread_radius: px(0.0),
                                        }])
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .text_xs()
                                        .child(
                                            div()
                                                .text_color(ThemeTokens::color(if is_rejection {
                                                    tokens.danger
                                                } else {
                                                    tokens.text_primary
                                                }))
                                                .truncate()
                                                .child(
                                                    self.state.shown(&sanitize_single_line(&msg)),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .id("dismiss-status")
                                                .cursor_pointer()
                                                .p_0p5()
                                                .rounded_full()
                                                .hover(|s| {
                                                    s.bg(ThemeTokens::color(tokens.surface_subtle))
                                                })
                                                .flex()
                                                .items_center()
                                                .child(lucide_icon(
                                                    Icon::X,
                                                    12.0,
                                                    tokens.text_muted,
                                                ))
                                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                                    app.state.status_message = None;
                                                    cx.notify();
                                                })),
                                        ),
                                ),
                        )
                    }),
            )
    }

    fn render_outgoing_settings_layer(
        &mut self,
        vp_width: f32,
        window: &Window,
        tokens: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let (show_raw, feedback) = match &self.closing_settings {
            Some(snapshot) => (
                snapshot.raw_editor_open,
                snapshot
                    .feedback_message
                    .clone()
                    .map(|msg| (msg, snapshot.feedback_is_error)),
            ),
            None => (false, None),
        };
        let backup = (show_raw || feedback.is_some())
            .then(|| self.state.settings.apply_exit_preview(show_raw, feedback));
        let layer = div()
            .id("settings-exit-layer")
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .bg(ThemeTokens::color(tokens.surface_chrome))
            .text_color(ThemeTokens::color(tokens.text_primary))
            .child(titlebar::render_settings_exit_titlebar(
                window,
                self.state.appearance.density.is_compact(),
                tokens,
            ))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(settings::render_settings_workspace(
                        vp_width, self, tokens, cx,
                    )),
            )
            .into_any_element();
        if let Some(backup) = backup {
            self.state.settings.restore_exit_preview(backup);
        }
        layer
    }
}

#[derive(Clone, Debug)]
struct ClosingSettingsSnapshot {
    raw_editor_open: bool,
    feedback_message: Option<String>,
    feedback_is_error: bool,
}

pub(crate) const STREAMING_MODEL_SWITCH_NOTICE: &str =
    "Wait for the current turn to finish before switching models.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum ModelPickerOrigin {
    #[default]
    Main,
    Side(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModelSelectionOutcome {
    BlockedStreaming,
    ReselectCurrent,
    Switch,
}

#[derive(Clone, Debug)]
pub(crate) struct VisibleModelRow {
    pub(crate) spec: ModelSpec,
    /// Exact flex-child index within `#model-selector-list`, accounting for group headers.
    pub(crate) list_child_index: usize,
}

pub(crate) fn flatten_visible_models(groups: &[ProviderGroup]) -> Vec<VisibleModelRow> {
    let mut rows = Vec::new();
    let mut child_idx = 0usize;
    for group in groups {
        for (index, spec) in group.models.iter().enumerate() {
            if index == 0 || group.models[index - 1].acp_agent != spec.acp_agent {
                child_idx += 1;
            }
            rows.push(VisibleModelRow {
                spec: spec.clone(),
                list_child_index: child_idx,
            });
            child_idx += 1;
        }
    }
    rows
}

pub(crate) fn clamp_picker_index(idx: usize, len: usize) -> usize {
    if len == 0 { 0 } else { idx.min(len - 1) }
}

pub(crate) fn move_picker_index(current: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let cur = current.min(len - 1) as isize;
    let max = (len - 1) as isize;
    (cur + delta).clamp(0, max) as usize
}

pub(crate) fn classify_model_selection(streaming: bool, reselect: bool) -> ModelSelectionOutcome {
    if streaming {
        ModelSelectionOutcome::BlockedStreaming
    } else if reselect {
        ModelSelectionOutcome::ReselectCurrent
    } else {
        ModelSelectionOutcome::Switch
    }
}
#[derive(IntoElement)]
pub(crate) struct Loading {
    key: gpui::SharedString,
    label: &'static str,
    size: f32,
    text_size: f32,
    foreground: u32,
    secondary: u32,
    reduced: bool,
    immediate_label: bool,
    action: Option<gpui::AnyElement>,
}

impl Loading {
    pub(crate) fn new(label: &'static str, size: f32, tokens: &ThemeTokens, reduced: bool) -> Self {
        Self {
            key: gpui::SharedString::from(label),
            label,
            size,
            text_size: crate::theme::font_size::TRIGGER,
            foreground: tokens.text_primary,
            action: None,
            secondary: tokens.text_secondary,
            reduced,
            immediate_label: false,
        }
    }

    pub(crate) fn inline(label: &'static str, tokens: &ThemeTokens, reduced: bool) -> Self {
        Self::new(label, 14.0, tokens, reduced)
    }

    pub(crate) fn key(mut self, key: impl Into<gpui::SharedString>) -> Self {
        self.key = key.into();
        self
    }

    pub(crate) fn immediate_label(mut self) -> Self {
        self.immediate_label = true;
        self
    }

    pub(crate) fn text_size(mut self, size: f32) -> Self {
        self.text_size = size;
        self
    }

    pub(crate) fn color_secondary(mut self, color: u32) -> Self {
        self.secondary = color;
        self
    }
}

impl RenderOnce for Loading {
    fn render(self, window: &mut Window, cx: &mut gpui::App) -> impl IntoElement {
        // GPUI drops this clock when the wait leaves the view.
        let clock = window.use_keyed_state(self.key, cx, |_, cx| {
            let delay = Duration::from_millis(180);
            cx.spawn(async move |weak, cx| {
                cx.background_executor().timer(delay).await;
                let _ = weak.update(cx, |start, cx| {
                    *start = Some(Instant::now());
                    cx.notify();
                });
            })
            .detach();
            None::<Instant>
        });
        let start = *clock.read(cx);
        let inline = self.size <= 24.0;
        let show_mark = start.is_some();
        let show_label = show_mark || self.immediate_label;
        div()
            .flex()
            .items_center()
            .when(inline, |el| el.gap_1p5().min_h(px(self.size.max(16.0))))
            .when(!inline, |el| el.flex_col().gap_2())
            .text_size(px(self.text_size))
            .text_color(ThemeTokens::color(self.secondary))
            .when(self.immediate_label && inline && !show_mark, |el| {
                el.child(div().w(px(self.size)).h(px(self.size)).flex_shrink_0())
            })
            .when_some(start, |el, start| {
                el.child(
                    crate::zeal_mark::ZealMark::breathe(start)
                        .size_px(self.size)
                        .color(self.foreground)
                        .reduced_motion(self.reduced),
                )
            })
            .when(show_label, |el| el.child(self.label).children(self.action))
    }
}

#[cfg(test)]
mod model_picker_tests {
    use super::*;
    use crate::models::{ProviderBrand, ReasoningLevel};
    use zeal_protocol::BackendKind;

    fn sample_spec(id: &str, name: &str, backend: BackendKind, brand: ProviderBrand) -> ModelSpec {
        ModelSpec {
            id: id.to_string(),
            display_name: name.to_string(),
            description: String::new(),
            provider: brand,
            backend,
            acp_agent: None,
            supported_reasoning: vec![ReasoningLevel::Off, ReasoningLevel::Medium],
            default_reasoning: Some(ReasoningLevel::Medium),
            unset_display_reasoning: Some(ReasoningLevel::Medium),
            context_window_tokens: 128_000,
            tag: None,
            is_default: false,
        }
    }

    #[test]
    fn flatten_visible_models_tracks_header_offsets_for_scroll() {
        let groups = vec![
            ProviderGroup {
                brand: ProviderBrand::Anthropic,
                models: vec![
                    sample_spec(
                        "m1",
                        "Model 1",
                        BackendKind::Native,
                        ProviderBrand::Anthropic,
                    ),
                    sample_spec(
                        "m2",
                        "Model 2",
                        BackendKind::Native,
                        ProviderBrand::Anthropic,
                    ),
                ],
            },
            ProviderGroup {
                brand: ProviderBrand::OpenAi,
                models: vec![sample_spec(
                    "m3",
                    "Model 3",
                    BackendKind::Native,
                    ProviderBrand::OpenAi,
                )],
            },
        ];

        let rows = flatten_visible_models(&groups);
        assert_eq!(rows.len(), 3);
        // Header 0 -> child 0, m1 -> 1, m2 -> 2, Header 1 -> child 3, m3 -> 4
        assert_eq!(rows[0].spec.id, "m1");
        assert_eq!(rows[0].list_child_index, 1);
        assert_eq!(rows[1].spec.id, "m2");
        assert_eq!(rows[1].list_child_index, 2);
        assert_eq!(rows[2].spec.id, "m3");
        assert_eq!(rows[2].list_child_index, 4);

        // Consecutive CLI groups share a single "CLI" header child index.
        let cli_groups = vec![
            ProviderGroup {
                brand: ProviderBrand::ClaudeCode,
                models: vec![sample_spec(
                    "",
                    "Claude (default)",
                    BackendKind::Claude,
                    ProviderBrand::ClaudeCode,
                )],
            },
            ProviderGroup {
                brand: ProviderBrand::Codex,
                models: vec![sample_spec(
                    "",
                    "Codex (default)",
                    BackendKind::Codex,
                    ProviderBrand::Codex,
                )],
            },
            ProviderGroup {
                brand: ProviderBrand::Acp,
                models: vec![sample_spec(
                    "agy",
                    "Antigravity",
                    BackendKind::Acp,
                    ProviderBrand::Acp,
                )],
            },
        ];
        let cli_rows = flatten_visible_models(&cli_groups);
        assert_eq!(cli_rows.len(), 3);
        assert_eq!(cli_rows[0].list_child_index, 1);
        assert_eq!(cli_rows[1].list_child_index, 3);
        assert_eq!(cli_rows[2].list_child_index, 5);
    }

    #[test]
    fn picker_index_moves_and_clamps_safely() {
        assert_eq!(clamp_picker_index(5, 0), 0);
        assert_eq!(clamp_picker_index(5, 3), 2);
        assert_eq!(move_picker_index(0, -1, 0), 0);
        assert_eq!(move_picker_index(0, 1, 0), 0);
        assert_eq!(move_picker_index(0, -1, 3), 0);
        assert_eq!(move_picker_index(0, 1, 3), 1);
        assert_eq!(move_picker_index(1, 1, 3), 2);
        assert_eq!(move_picker_index(2, 1, 3), 2);
        assert_eq!(move_picker_index(2, -1, 3), 1);
        assert_eq!(move_picker_index(99, -1, 3), 1);
    }

    #[test]
    fn classify_model_selection_handles_streaming_reselect_and_switch() {
        for reselect in [false, true] {
            assert_eq!(
                classify_model_selection(true, reselect),
                ModelSelectionOutcome::BlockedStreaming
            );
        }
        assert_eq!(
            classify_model_selection(false, true),
            ModelSelectionOutcome::ReselectCurrent
        );
        assert_eq!(
            classify_model_selection(false, false),
            ModelSelectionOutcome::Switch
        );
    }

    #[test]
    fn tooltip_and_single_line_field_contrast_across_themes() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let t = ThemeTokens::for_mode(mode, SurfaceStyle::Solid);
            let value_ratio = crate::theme::contrast_ratio(
                t.text_primary,
                t.surface_input_subtle,
                t.popover_bg(),
            );
            let placeholder_ratio =
                crate::theme::contrast_ratio(t.text_muted, t.surface_input_subtle, t.popover_bg());
            assert!(
                value_ratio >= 4.5,
                "single-line value contrast {value_ratio:.2} in {mode:?}"
            );
            assert!(
                placeholder_ratio >= 4.5,
                "single-line placeholder contrast {placeholder_ratio:.2} in {mode:?}"
            );
            let tip_ratio =
                crate::theme::contrast_ratio(t.text_primary, t.popover_bg(), t.surface_canvas);
            assert!(
                tip_ratio >= 4.5,
                "tooltip contrast {tip_ratio:.2} in {mode:?}"
            );
        }
    }
}
