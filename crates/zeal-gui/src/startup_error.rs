//! Sanitized desktop startup error classification and GPUI recovery window.

use crate::theme::{SurfaceStyle, ThemeMode, ThemeTokens, font_size, radius, space};
use crate::{GuiError, fonts, icons};
use gpui::{
    App, AppContext, Application, Bounds, ClipboardItem, Context, FocusHandle, FontWeight,
    IntoElement, KeyDownEvent, ParentElement, Render, Styled, TitlebarOptions, Window,
    WindowBounds, WindowOptions, div, point, prelude::*, px, size,
};
use std::path::PathBuf;
use std::time::Duration;
use zeal_core::{CoreError, ZealPaths};
use zeal_daemon::{DaemonClient, DaemonError, StopOutcome};
use zeal_protocol::redact_secrets;

/// Maximum time to wait for the daemon to stop from the recovery window.
const STOP_WAIT: Duration = Duration::from_secs(15);

/// High-level category of a desktop startup failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartupErrorKind {
    InaccessibleDirectory,
    InvalidConfig,
    DaemonConnectionFailed,
    Other,
}

impl StartupErrorKind {
    /// Human-readable label shown beside the status icon and in plain-text diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::InaccessibleDirectory => "Inaccessible directory",
            Self::InvalidConfig => "Invalid configuration",
            Self::DaemonConnectionFailed => "Daemon connection failed",
            Self::Other => "Startup error",
        }
    }
}

/// Sanitized startup failure report safe to render, log, and copy to the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupErrorReport {
    pub kind: StartupErrorKind,
    pub title: String,
    pub summary: String,
    pub config_path: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub log_path: Option<PathBuf>,
    pub ipc_endpoint: Option<String>,
    pub recovery_steps: Vec<String>,
}

impl StartupErrorReport {
    /// Builds a report for a failure resolving Zeal's base directories.
    #[must_use]
    pub fn from_paths_error(
        err: &CoreError,
        paths: Option<&ZealPaths>,
        log_path: Option<PathBuf>,
    ) -> Self {
        let mut report = Self::from_core_error(err, paths, log_path);
        if matches!(report.kind, StartupErrorKind::Other) {
            report.kind = StartupErrorKind::InaccessibleDirectory;
            report.title = "Zeal could not resolve its directories".to_string();
        }
        report
    }

    /// Builds a sanitized report from a [`CoreError`].
    #[must_use]
    pub fn from_core_error(
        err: &CoreError,
        paths: Option<&ZealPaths>,
        log_path: Option<PathBuf>,
    ) -> Self {
        let mut config_path = paths.map(|p| p.config_file.clone());
        let state_dir = paths.map(|p| p.state_dir.clone());
        let ipc_endpoint = paths.map(|p| sanitize(&p.ipc_endpoint));
        let detail = sanitize(&err.to_string());

        match err {
            CoreError::ConfigParse { path, .. } => {
                config_path = Some(path.clone());
                let cfg_display = path.display().to_string();
                Self {
                    kind: StartupErrorKind::InvalidConfig,
                    title: "Configuration could not be loaded".to_string(),
                    summary: sanitize(&format!(
                        "{detail}. Zeal left your configuration file unchanged and did not overwrite it."
                    )),
                    config_path,
                    state_dir,
                    log_path,
                    ipc_endpoint,
                    recovery_steps: vec![
                        sanitize(&format!(
                            "Fix the error in {cfg_display}, or move it aside to start with defaults."
                        )),
                        "If a background daemon is still running, use Stop Daemon below or run `zeal daemon stop` (works even with invalid config).".to_string(),
                        "Restart Zeal once the configuration file is valid.".to_string(),
                    ],
                }
            }
            CoreError::Io { path, .. } => {
                let target = path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "a required directory or file".to_string());
                Self {
                    kind: StartupErrorKind::InaccessibleDirectory,
                    title: "Zeal could not access a required folder".to_string(),
                    summary: sanitize(&format!(
                        "Could not access {target}: {detail}. Existing configuration files were not modified."
                    )),
                    config_path,
                    state_dir,
                    log_path,
                    ipc_endpoint,
                    recovery_steps: vec![
                        "Check that the config and state paths exist as directories (not regular files) and are writable by your user.".to_string(),
                        "Verify ZEAL_CONFIG_DIR and ZEAL_STATE_DIR if they are set in your environment.".to_string(),
                        "If a background daemon is running, use Stop Daemon below or run `zeal daemon stop`, then restart Zeal.".to_string(),
                    ],
                }
            }
            CoreError::Acl(_) | CoreError::HomeDirUnavailable => Self {
                kind: StartupErrorKind::InaccessibleDirectory,
                title: "Zeal could not access a required folder".to_string(),
                summary: sanitize(&format!(
                    "{detail}. Existing configuration files were not modified."
                )),
                config_path,
                state_dir,
                log_path,
                ipc_endpoint,
                recovery_steps: vec![
                    "Check folder permissions and ensure your user profile directory is available.".to_string(),
                    "Or set ZEAL_CONFIG_DIR and ZEAL_STATE_DIR to writable owner-only directories.".to_string(),
                    "Restart Zeal after fixing directory access.".to_string(),
                ],
            },
            CoreError::Sqlite(_) => Self {
                kind: StartupErrorKind::Other,
                title: "Zeal could not open its session database".to_string(),
                summary: sanitize(&format!(
                    "{detail}. Your configuration file was not modified."
                )),
                config_path,
                state_dir,
                log_path,
                ipc_endpoint,
                recovery_steps: vec![
                    "If another Zeal process is holding the database, use Stop Daemon below or run `zeal daemon stop`.".to_string(),
                    "Check that the state directory is writable and has free disk space.".to_string(),
                    "Inspect the diagnostic log for more details before restarting Zeal.".to_string(),
                ],
            },
            _ => Self::other("Zeal could not start", &detail, paths, log_path),
        }
    }

    /// Builds a sanitized report from a [`GuiError`].
    #[must_use]
    pub fn from_gui_error(
        err: &GuiError,
        paths: Option<&ZealPaths>,
        log_path: Option<PathBuf>,
    ) -> Self {
        match err {
            GuiError::Core(core_err) => Self::from_core_error(core_err, paths, log_path),
            GuiError::Daemon(DaemonError::Core(core_err)) => {
                Self::from_core_error(core_err, paths, log_path)
            }
            GuiError::Daemon(daemon_err) => {
                let title = match daemon_err {
                    DaemonError::Updated => "Zeal was updated",
                    DaemonError::AuthRejected(_) => "Could not authenticate with the Zeal daemon",
                    DaemonError::SpawnTimeout => "Zeal daemon did not start in time",
                    DaemonError::PipeAlreadyBound(_) => "Zeal daemon endpoint is already in use",
                    DaemonError::Security(_) => "Zeal daemon security check failed",
                    _ => "Could not connect to the Zeal daemon",
                };
                let detail = sanitize(&daemon_err.to_string());
                Self {
                    kind: StartupErrorKind::DaemonConnectionFailed,
                    title: title.to_string(),
                    summary: sanitize(&format!(
                        "{detail}. Your configuration file was not modified."
                    )),
                    config_path: paths.map(|p| p.config_file.clone()),
                    state_dir: paths.map(|p| p.state_dir.clone()),
                    log_path,
                    ipc_endpoint: paths.map(|p| sanitize(&p.ipc_endpoint)),
                    recovery_steps: vec![
                        "Use Stop Daemon below or run `zeal daemon stop` to clear a stale or incompatible daemon.".to_string(),
                        "Check the diagnostic log and state directory permissions (control.token and IPC endpoint).".to_string(),
                        "If ZEAL_IPC_ENDPOINT is set, verify no other process owns that endpoint, then restart Zeal.".to_string(),
                    ],
                }
            }
            GuiError::Bridge(msg) => Self {
                kind: StartupErrorKind::DaemonConnectionFailed,
                title: "Could not initialize the desktop bridge".to_string(),
                summary: sanitize(&format!("{msg}. Your configuration file was not modified.")),
                config_path: paths.map(|p| p.config_file.clone()),
                state_dir: paths.map(|p| p.state_dir.clone()),
                log_path,
                ipc_endpoint: paths.map(|p| sanitize(&p.ipc_endpoint)),
                recovery_steps: vec![
                    "Use Stop Daemon below or run `zeal daemon stop`, then restart Zeal."
                        .to_string(),
                    "Inspect the diagnostic log for details.".to_string(),
                ],
            },
            GuiError::Window(msg) => Self::other(
                "Zeal could not open its desktop window",
                msg,
                paths,
                log_path,
            ),
        }
    }

    /// Builds a sanitized fallback report for any other startup failure.
    #[must_use]
    pub fn other(
        title: &str,
        detail: &str,
        paths: Option<&ZealPaths>,
        log_path: Option<PathBuf>,
    ) -> Self {
        Self {
            kind: StartupErrorKind::Other,
            title: sanitize(title),
            summary: sanitize(detail),
            config_path: paths.map(|p| p.config_file.clone()),
            state_dir: paths.map(|p| p.state_dir.clone()),
            log_path,
            ipc_endpoint: paths.map(|p| sanitize(&p.ipc_endpoint)),
            recovery_steps: vec![
                "Check the diagnostic paths below; your configuration file was not overwritten.".to_string(),
                "If a background daemon is running, use Stop Daemon below or run `zeal daemon stop`.".to_string(),
                "Fix the reported issue and restart Zeal.".to_string(),
            ],
        }
    }

    /// Formats a plain-text, secret-redacted diagnostic summary for logs, stderr,
    /// and clipboard copy.
    #[must_use]
    pub fn format_diagnostic_text(&self) -> String {
        let mut lines = Vec::new();
        lines.push(format!(
            "Zeal Startup Error ({}): {}",
            self.kind.label(),
            self.title
        ));
        lines.push(String::new());
        lines.push(self.summary.clone());

        let mut paths = Vec::new();
        if let Some(ref p) = self.config_path {
            paths.push(format!("Config file: {}", p.display()));
        }
        if let Some(ref p) = self.state_dir {
            paths.push(format!("State directory: {}", p.display()));
        }
        if let Some(ref p) = self.log_path {
            paths.push(format!("Diagnostic log: {}", p.display()));
        }
        if let Some(ref ep) = self.ipc_endpoint {
            paths.push(format!("IPC endpoint: {ep}"));
        }
        if !paths.is_empty() {
            lines.push(String::new());
            lines.push("Paths:".to_string());
            lines.extend(paths);
        }

        if !self.recovery_steps.is_empty() {
            lines.push(String::new());
            lines.push("Recovery steps:".to_string());
            for (idx, step) in self.recovery_steps.iter().enumerate() {
                lines.push(format!("{}. {step}", idx + 1));
            }
        }
        sanitize(&lines.join("\n"))
    }
}

fn sanitize(text: &str) -> String {
    redact_secrets(text)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum StopDaemonState {
    Idle,
    Stopping,
    Stopped(String),
    Busy(String),
    Failed(String),
}

pub(super) struct StartupErrorView {
    report: StartupErrorReport,
    paths: Option<ZealPaths>,
    stop_state: StopDaemonState,
    copied: bool,
    root_focus: FocusHandle,
    stop_focus: FocusHandle,
    force_stop_focus: FocusHandle,
    copy_focus: FocusHandle,
    close_focus: FocusHandle,
}

impl StartupErrorView {
    pub(super) fn new(
        report: StartupErrorReport,
        paths: Option<ZealPaths>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let root_focus = cx.focus_handle();
        let stop_focus = cx.focus_handle();
        let force_stop_focus = cx.focus_handle();
        let copy_focus = cx.focus_handle();
        let close_focus = cx.focus_handle();
        // Focus the primary safe recovery action or Close so keyboard users can act immediately.
        if paths.is_some() {
            stop_focus.focus(window);
        } else {
            close_focus.focus(window);
        }
        Self {
            report,
            paths,
            stop_state: StopDaemonState::Idle,
            copied: false,
            root_focus,
            stop_focus,
            force_stop_focus,
            copy_focus,
            close_focus,
        }
    }

    fn trigger_stop_daemon(&mut self, force: bool, cx: &mut Context<Self>) {
        if matches!(self.stop_state, StopDaemonState::Stopping) {
            return;
        }
        let Some(paths) = self.paths.clone() else {
            return;
        };
        self.stop_state = StopDaemonState::Stopping;
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        let spawn_res = std::thread::Builder::new()
            .name("zeal-stop-daemon".to_string())
            .spawn(move || {
                let res = stop_daemon_blocking(&paths, force);
                let _ = tx.send(res);
            });
        if let Err(err) = spawn_res {
            self.stop_state = StopDaemonState::Failed(sanitize(&format!(
                "Could not start daemon shutdown task: {err}"
            )));
            cx.notify();
            return;
        }

        cx.spawn(async move |this, cx| {
            let outcome = rx.await;
            let _ = this.update(cx, |view, cx| {
                view.stop_state = match outcome {
                    Ok(Ok(StopOutcome::NotRunning)) => {
                        StopDaemonState::Stopped("Zeal daemon is not running.".to_string())
                    }
                    Ok(Ok(StopOutcome::Stopped)) => {
                        StopDaemonState::Stopped("Zeal daemon stopped safely.".to_string())
                    }
                    Ok(Ok(StopOutcome::Busy(reason))) => StopDaemonState::Busy(sanitize(&reason)),
                    Ok(Err(err)) => StopDaemonState::Failed(sanitize(&err.to_string())),
                    Err(_) => StopDaemonState::Failed(
                        "Daemon shutdown task exited unexpectedly.".to_string(),
                    ),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn copy_diagnostics(&mut self, cx: &mut Context<Self>) {
        let text = self.report.format_diagnostic_text();
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied = true;
        cx.notify();
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            cx.quit();
            return;
        }
        if key == "tab" {
            let shift = event.keystroke.modifiers.shift;
            let mut order = Vec::with_capacity(4);
            if self.paths.is_some() {
                order.push(&self.stop_focus);
            }
            if matches!(self.stop_state, StopDaemonState::Busy(_)) && self.paths.is_some() {
                order.push(&self.force_stop_focus);
            }
            order.push(&self.copy_focus);
            order.push(&self.close_focus);
            if !order.is_empty() {
                let current = order.iter().position(|handle| handle.is_focused(window));
                let next_idx = match (current, shift) {
                    (Some(idx), false) => (idx + 1) % order.len(),
                    (Some(idx), true) => (idx + order.len() - 1) % order.len(),
                    (None, false) => 0,
                    (None, true) => order.len() - 1,
                };
                order[next_idx].focus(window);
            }
            return;
        }
        if key == "enter" || key == "space" {
            if self.stop_focus.is_focused(window) {
                self.trigger_stop_daemon(false, cx);
            } else if self.force_stop_focus.is_focused(window) {
                self.trigger_stop_daemon(true, cx);
            } else if self.copy_focus.is_focused(window) {
                self.copy_diagnostics(cx);
            } else if self.close_focus.is_focused(window) {
                cx.quit();
            }
        }
    }

    fn path_row(label: &'static str, value: String, tokens: ThemeTokens) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .text_size(px(font_size::CAPTION))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(label),
            )
            .child(
                div()
                    .font_family("Geist Mono")
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(value),
            )
    }
}

fn stop_daemon_blocking(paths: &ZealPaths, force: bool) -> Result<StopOutcome, DaemonError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(DaemonError::Io)?;
    rt.block_on(DaemonClient::stop_daemon(paths, force, STOP_WAIT))
}

impl Render for StartupErrorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = ThemeTokens::for_mode(ThemeMode::Dark, SurfaceStyle::Solid);
        let has_paths = self.paths.is_some();
        let is_stopping = matches!(self.stop_state, StopDaemonState::Stopping);
        let is_busy = matches!(self.stop_state, StopDaemonState::Busy(_));

        let stop_focused = self.stop_focus.is_focused(window);
        let force_focused = self.force_stop_focus.is_focused(window);
        let copy_focused = self.copy_focus.is_focused(window);
        let close_focused = self.close_focus.is_focused(window);

        let mut path_items = Vec::new();
        if let Some(ref p) = self.report.config_path {
            path_items.push(("Config file", p.display().to_string()));
        }
        if let Some(ref p) = self.report.state_dir {
            path_items.push(("State directory", p.display().to_string()));
        }
        if let Some(ref p) = self.report.log_path {
            path_items.push(("Diagnostic log", p.display().to_string()));
        }
        if let Some(ref ep) = self.report.ipc_endpoint {
            path_items.push(("IPC endpoint", ep.clone()));
        }

        let status_banner = match &self.stop_state {
            StopDaemonState::Idle => None,
            StopDaemonState::Stopping => Some((
                tokens.status_warning_bg,
                tokens.warning,
                icons::Icon::Clock,
                "Stopping Zeal daemon...".to_string(),
            )),
            StopDaemonState::Stopped(msg) => Some((
                tokens.status_ready_bg,
                tokens.status_ready_text,
                icons::Icon::Check,
                msg.clone(),
            )),
            StopDaemonState::Busy(reason) => Some((
                tokens.status_warning_bg,
                tokens.warning,
                icons::Icon::TriangleExclamationPoint,
                format!("{reason} Use Force Stop to interrupt running work."),
            )),
            StopDaemonState::Failed(msg) => Some((
                tokens.status_danger_bg,
                tokens.danger,
                icons::Icon::TriangleExclamationPoint,
                format!("Could not stop daemon: {msg}"),
            )),
        };

        div()
            .id("startup-error-root")
            .track_focus(&self.root_focus)
            .on_key_down(cx.listener(Self::handle_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(ThemeTokens::color(tokens.surface_chrome))
            .font_family("Geist")
            .text_size(px(font_size::BASE))
            .text_color(ThemeTokens::color(tokens.text_primary))
            .p(px(space::XL))
            .gap(px(space::LG))
            .child(
                div()
                    .id("startup-error-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(space::LG))
                    .child(
                        // Header: status icon + kind badge + plain-language title
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(space::SM))
                            .child(
                                div().flex().items_center().gap(px(space::SM)).child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(space::XS))
                                        .px(px(space::SM))
                                        .py(px(space::XS))
                                        .rounded(px(radius::CONTROL))
                                        .bg(ThemeTokens::color(tokens.status_danger_bg))
                                        .child(icons::lucide_icon(
                                            icons::Icon::TriangleExclamationPoint,
                                            13.0,
                                            tokens.danger,
                                        ))
                                        .child(
                                            div()
                                                .text_size(px(font_size::TRIGGER))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ThemeTokens::color(tokens.danger))
                                                .child(self.report.kind.label()),
                                        ),
                                ),
                            )
                            .child(
                                div()
                                    .text_size(px(font_size::PAGE_TITLE))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .child(self.report.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(font_size::BASE))
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(self.report.summary.clone()),
                            ),
                    )
                    // Diagnostic paths card
                    .when(!path_items.is_empty(), |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(space::MD))
                                .p(px(space::LG))
                                .rounded(px(radius::CARD))
                                .bg(ThemeTokens::color(tokens.surface_raised))
                                .border_1()
                                .border_color(ThemeTokens::color(tokens.border_subtle))
                                .children(
                                    path_items
                                        .into_iter()
                                        .map(|(label, value)| Self::path_row(label, value, tokens)),
                                ),
                        )
                    })
                    // Recovery steps
                    .when(!self.report.recovery_steps.is_empty(), |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(space::SM))
                                .child(
                                    div()
                                        .text_size(px(font_size::SECTION_HEADER))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ThemeTokens::color(tokens.text_secondary))
                                        .child("How to recover"),
                                )
                                .children(self.report.recovery_steps.iter().enumerate().map(
                                    |(idx, step)| {
                                        div()
                                            .flex()
                                            .gap(px(space::SM))
                                            .text_size(px(font_size::BASE))
                                            .text_color(ThemeTokens::color(tokens.text_primary))
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_color(ThemeTokens::color(
                                                        tokens.text_secondary,
                                                    ))
                                                    .child(format!("{}.", idx + 1)),
                                            )
                                            .child(div().flex_1().child(step.clone()))
                                    },
                                )),
                        )
                    })
                    // Daemon stop status feedback
                    .when_some(status_banner, |el, (bg, fg, icon, msg)| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(space::SM))
                                .px(px(space::MD))
                                .py(px(space::SM))
                                .rounded(px(radius::CONTROL))
                                .bg(ThemeTokens::color(bg))
                                .child(icons::lucide_icon(icon, 14.0, fg))
                                .child(
                                    div()
                                        .flex_1()
                                        .text_size(px(font_size::TRIGGER))
                                        .text_color(ThemeTokens::color(fg))
                                        .child(msg),
                                ),
                        )
                    }),
            )
            // Action bar
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(space::SM))
                    .pt(px(space::MD))
                    .border_t_1()
                    .border_color(ThemeTokens::color(tokens.border_hairline))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(space::SM))
                            .when(has_paths, |el| {
                                el.child(
                                    div()
                                        .id("startup-stop-daemon-btn")
                                        .track_focus(&self.stop_focus)
                                        .flex()
                                        .items_center()
                                        .gap(px(space::XS))
                                        .px(px(space::MD))
                                        .py(px(space::SM))
                                        .rounded(px(radius::CONTROL))
                                        .bg(ThemeTokens::color(if is_stopping {
                                            tokens.surface_subtle
                                        } else {
                                            tokens.surface_button_secondary
                                        }))
                                        .border_1()
                                        .border_color(ThemeTokens::color(if stop_focused {
                                            tokens.accent
                                        } else {
                                            tokens.border_subtle
                                        }))
                                        .cursor_pointer()
                                        .when(!is_stopping, |btn| {
                                            btn.hover(|s| {
                                                s.bg(ThemeTokens::color(
                                                    tokens.surface_button_secondary_hover,
                                                ))
                                            })
                                        })
                                        .text_size(px(font_size::BUTTON))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ThemeTokens::color(if is_stopping {
                                            tokens.text_secondary
                                        } else {
                                            tokens.text_primary
                                        }))
                                        .child(icons::lucide_icon(
                                            icons::Icon::Square,
                                            13.0,
                                            if is_stopping {
                                                tokens.text_secondary
                                            } else {
                                                tokens.text_primary
                                            },
                                        ))
                                        .child(if is_stopping {
                                            "Stopping..."
                                        } else {
                                            "Stop Daemon"
                                        })
                                        .on_click(cx.listener(|view, _ev, _w, cx| {
                                            view.trigger_stop_daemon(false, cx);
                                        })),
                                )
                            })
                            .when(has_paths && is_busy, |el| {
                                el.child(
                                    div()
                                        .id("startup-force-stop-btn")
                                        .track_focus(&self.force_stop_focus)
                                        .flex()
                                        .items_center()
                                        .gap(px(space::XS))
                                        .px(px(space::MD))
                                        .py(px(space::SM))
                                        .rounded(px(radius::CONTROL))
                                        .bg(ThemeTokens::color(tokens.status_danger_bg))
                                        .border_1()
                                        .border_color(ThemeTokens::color(if force_focused {
                                            tokens.accent
                                        } else {
                                            tokens.danger
                                        }))
                                        .cursor_pointer()
                                        .text_size(px(font_size::BUTTON))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ThemeTokens::color(tokens.danger))
                                        .child("Force Stop")
                                        .on_click(cx.listener(|view, _ev, _w, cx| {
                                            view.trigger_stop_daemon(true, cx);
                                        })),
                                )
                            })
                            .child(
                                div()
                                    .id("startup-copy-diagnostics-btn")
                                    .track_focus(&self.copy_focus)
                                    .flex()
                                    .items_center()
                                    .gap(px(space::XS))
                                    .px(px(space::MD))
                                    .py(px(space::SM))
                                    .rounded(px(radius::CONTROL))
                                    .bg(ThemeTokens::color(tokens.surface_button_secondary))
                                    .border_1()
                                    .border_color(ThemeTokens::color(if copy_focused {
                                        tokens.accent
                                    } else {
                                        tokens.border_subtle
                                    }))
                                    .cursor_pointer()
                                    .hover(|s| {
                                        s.bg(ThemeTokens::color(
                                            tokens.surface_button_secondary_hover,
                                        ))
                                    })
                                    .text_size(px(font_size::BUTTON))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .child(icons::lucide_icon(
                                        if self.copied {
                                            icons::Icon::Check
                                        } else {
                                            icons::Icon::Copy
                                        },
                                        13.0,
                                        if self.copied {
                                            tokens.status_ready_text
                                        } else {
                                            tokens.text_secondary
                                        },
                                    ))
                                    .child(if self.copied {
                                        "Copied"
                                    } else {
                                        "Copy Diagnostics"
                                    })
                                    .on_click(cx.listener(|view, _ev, _w, cx| {
                                        view.copy_diagnostics(cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("startup-close-btn")
                            .track_focus(&self.close_focus)
                            .flex()
                            .items_center()
                            .gap(px(space::XS))
                            .px(px(space::LG))
                            .py(px(space::SM))
                            .rounded(px(radius::CONTROL))
                            .bg(ThemeTokens::color(tokens.accent))
                            .border_1()
                            .border_color(ThemeTokens::color(if close_focused {
                                tokens.text_primary
                            } else {
                                tokens.accent
                            }))
                            .cursor_pointer()
                            .text_size(px(font_size::BUTTON))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ThemeTokens::color(tokens.surface_chrome))
                            .child("Close")
                            .on_click(cx.listener(|_view, _ev, _w, cx| {
                                cx.quit();
                            })),
                    ),
            )
    }
}

/// Opens a lightweight GPUI recovery window displaying a sanitized startup failure
/// report and accessible recovery actions without overwriting configuration.
pub fn run_startup_error_window(
    report: StartupErrorReport,
    paths: Option<ZealPaths>,
) -> Result<(), GuiError> {
    let open_err: std::sync::Arc<std::sync::Mutex<Option<GuiError>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    let open_err_cb = std::sync::Arc::clone(&open_err);
    let mut report_slot = Some(report);
    let mut paths_slot = Some(paths);

    Application::new()
        .with_assets(icons::LucideAssets)
        .run(move |cx: &mut App| {
            fonts::register_bundled_fonts(cx);
            let Some(report) = report_slot.take() else {
                return;
            };
            let paths = paths_slot.take().flatten();
            let bounds = Bounds::centered(None, size(px(620.0), px(520.0)), cx);
            let result = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_background: ThemeTokens::window_background(SurfaceStyle::Solid),
                    app_id: Some("zeal".into()),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Zeal — Startup Error".into()),
                        appears_transparent: false,
                        traffic_light_position: Some(point(px(12.0), px(12.0))),
                    }),
                    ..Default::default()
                },
                |window, cx| {
                    crate::backdrop::install_window_system_menu(window);
                    cx.new(|cx| StartupErrorView::new(report, paths, window, cx))
                },
            );
            if let Err(err) = result {
                if let Ok(mut guard) = open_err_cb.lock() {
                    *guard = Some(GuiError::Window(err.to_string()));
                }
                cx.quit();
                return;
            }
            cx.activate(true);
        });

    if let Ok(mut guard) = open_err.lock()
        && let Some(err) = guard.take()
    {
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    fn sample_paths() -> ZealPaths {
        ZealPaths::from_dirs(
            PathBuf::from("/tmp/zeal-cfg"),
            PathBuf::from("/tmp/zeal-state"),
            "test-pipe".to_string(),
        )
    }

    #[test]
    fn classifies_inaccessible_directory_and_reports_paths() {
        let paths = sample_paths();
        let err = CoreError::Io {
            path: Some(paths.state_dir.clone()),
            source: io::Error::new(io::ErrorKind::PermissionDenied, "permission denied"),
        };
        let log_path = paths.state_dir.join("gui.log");
        let report =
            StartupErrorReport::from_core_error(&err, Some(&paths), Some(log_path.clone()));

        assert_eq!(report.kind, StartupErrorKind::InaccessibleDirectory);
        assert_eq!(report.config_path.as_ref(), Some(&paths.config_file));
        assert_eq!(report.state_dir.as_ref(), Some(&paths.state_dir));
        assert_eq!(report.log_path.as_ref(), Some(&log_path));
        assert_eq!(report.ipc_endpoint.as_deref(), Some("test-pipe"));
        assert!(report.summary.contains("not modified"));
        assert!(
            report
                .recovery_steps
                .iter()
                .any(|s| s.contains("zeal daemon stop"))
        );

        let text = report.format_diagnostic_text();
        assert!(text.contains(&paths.config_file.display().to_string()));
        assert!(text.contains(&paths.state_dir.display().to_string()));
        assert!(text.contains(&log_path.display().to_string()));
    }

    #[test]
    fn classifies_paths_error_as_inaccessible_directory() {
        let err = CoreError::HomeDirUnavailable;
        let report = StartupErrorReport::from_paths_error(&err, None, None);

        assert_eq!(report.kind, StartupErrorKind::InaccessibleDirectory);
        assert!(report.config_path.is_none());
        assert!(report.state_dir.is_none());
        assert!(report.format_diagnostic_text().contains("ZEAL_CONFIG_DIR"));
    }

    #[test]
    fn classifies_invalid_config_without_overwrite_or_secret_leak() {
        let paths = sample_paths();
        let secret = "sk-ant-api03-supersecretvalue1234567890";
        let err = CoreError::ConfigParse {
            path: paths.config_file.clone(),
            reason: format!("line 3: unexpected token near {secret}"),
        };
        let report = StartupErrorReport::from_core_error(&err, Some(&paths), None);

        assert_eq!(report.kind, StartupErrorKind::InvalidConfig);
        assert_eq!(report.config_path.as_ref(), Some(&paths.config_file));
        assert!(!report.summary.contains(secret));
        assert!(report.summary.contains("[REDACTED]"));
        assert!(report.summary.contains("did not overwrite"));
        assert!(
            report
                .recovery_steps
                .iter()
                .any(|s| s.contains("zeal daemon stop"))
        );

        let text = report.format_diagnostic_text();
        assert!(!text.contains(secret));
        assert!(text.contains(&paths.config_file.display().to_string()));
    }

    #[test]
    fn classifies_daemon_connection_failures_and_redacts_secrets() {
        let paths = sample_paths();
        let secret = "Bearer supersecrettoken12345678";
        let err = GuiError::Daemon(DaemonError::AuthRejected(format!("bad header {secret}")));
        let report = StartupErrorReport::from_gui_error(&err, Some(&paths), None);

        assert_eq!(report.kind, StartupErrorKind::DaemonConnectionFailed);
        assert!(!report.summary.contains("supersecrettoken12345678"));
        assert!(report.summary.contains("[REDACTED]"));
        assert!(report.ipc_endpoint.as_deref() == Some("test-pipe"));
        assert!(
            report
                .recovery_steps
                .iter()
                .any(|s| s.contains("zeal daemon stop"))
        );
    }

    #[test]
    fn classifies_daemon_core_config_error_as_invalid_config() {
        let paths = sample_paths();
        let err = GuiError::Daemon(DaemonError::Core(CoreError::ConfigParse {
            path: paths.config_file.clone(),
            reason: "line 1: invalid syntax".to_string(),
        }));
        let report = StartupErrorReport::from_gui_error(&err, Some(&paths), None);
        assert_eq!(report.kind, StartupErrorKind::InvalidConfig);
    }

    #[test]
    fn classifies_window_error_as_other_and_redacts() {
        let secret = "ghp_1234567890abcdefghijklmnopqrstuv";
        let err = GuiError::Window(format!("display init failed: {secret}"));
        let report = StartupErrorReport::from_gui_error(&err, None, None);

        assert_eq!(report.kind, StartupErrorKind::Other);
        assert!(!report.summary.contains(secret));
        assert!(report.summary.contains("[REDACTED]"));
    }
}
