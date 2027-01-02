//! Native GPUI desktop thin client for Zeal.

pub mod about;
pub mod actions;
pub mod activity_model;
pub mod anim;
mod backdrop;
pub mod branch_picker;
pub mod bridge;
pub mod browser_model;
pub mod connections;
pub mod fonts;
pub mod icons;
pub mod markdown;
pub mod models;
pub mod palette;
pub mod privacy;
pub mod projects;
pub mod provider_login;
pub mod right_pane;
pub mod sandbox_settings;
pub mod settings_model;
pub mod shortcuts;
pub mod startup_error;
pub mod state;
mod syntax;
pub mod terminal_model;
pub mod text_cursor;
pub mod theme;
mod transcript_rows;
pub mod views;
pub mod zeal_mark;

pub use bridge::GuiBridge;
pub use fonts::{MonoFontPreset, UiFontPreset};
pub use startup_error::{StartupErrorKind, StartupErrorReport, run_startup_error_window};
pub use theme::{
    GuiAppearance, SurfaceStyle, ThemeMode, ThemePreference, ThemePreset, ThemeTokens, UiDensity,
};
pub use zeal_protocol::PROTOCOL_VERSION;

use gpui::{
    App, AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, point, px,
    size,
};
use std::path::PathBuf;
use std::sync::Arc;
use thiserror::Error;
use zeal_core::{CoreEngine, CoreError, ZealPaths};
use zeal_daemon::DaemonError;
use zeal_protocol::{AutonomyMode, BackendKind};

/// Errors returned by `zeal-gui` transport or window initialization.
#[derive(Debug, Error)]
pub enum GuiError {
    /// Error communicating with `zeal-daemon`.
    #[error("daemon transport error: {0}")]
    Daemon(#[from] DaemonError),

    /// Error communicating with in-process `zeal-core`.
    #[error("in-process core error: {0}")]
    Core(#[from] CoreError),

    /// Error inside the background bridge thread or channel.
    #[error("bridge error: {0}")]
    Bridge(String),

    /// GPUI failed to open or initialize the desktop window.
    #[error("window error: {0}")]
    Window(String),
}

impl GuiError {
    /// What the user reads when there is no connection.
    #[must_use]
    pub fn recovery_guidance(&self) -> String {
        match self {
            Self::Daemon(err) => err.recovery_guidance(),
            other => other.to_string(),
        }
    }

    /// Whether connecting again can help.
    #[must_use]
    pub const fn can_reconnect(&self) -> bool {
        match self {
            Self::Daemon(err) => err.can_reconnect(),
            _ => true,
        }
    }
}

/// Options controlling how [`run_gui`] attaches to `zeal-daemon` (or runs
/// in-process) and initializes its GPUI desktop window.
pub struct GuiLaunchOptions {
    pub paths: ZealPaths,
    pub exe_path: PathBuf,
    pub no_daemon: bool,
    pub in_process_engine: Option<Arc<CoreEngine>>,
    pub session_id: Option<String>,
    pub workspace_root: Option<String>,
    pub backend: Option<BackendKind>,
    pub model: Option<String>,
    pub acp_agent: Option<String>,
    pub autonomy_mode: Option<AutonomyMode>,
    pub theme_mode: ThemeMode,
    pub surface_style: SurfaceStyle,
    pub reduced_motion: bool,
    /// `[privacy] mode`, so that nothing is drawn unmasked before settings arrive.
    pub privacy_mode: bool,
    pub log_path: Option<PathBuf>,
    pub build: about::BuildInfo,
}

fn connect(opts: &GuiLaunchOptions) -> Result<GuiBridge, GuiError> {
    let bridge = if opts.no_daemon {
        let engine = opts.in_process_engine.clone().ok_or_else(|| {
            GuiError::Bridge("missing in-process engine for --no-daemon mode".to_string())
        })?;
        GuiBridge::connect_in_process(engine)?
    } else {
        GuiBridge::connect_daemon(opts.paths.clone(), opts.exe_path.clone())?
    };

    Ok(bridge)
}

struct Connecting(ThemeTokens, bool);

impl gpui::Render for Connecting {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use gpui::prelude::*;
        gpui::div()
            .size_full()
            .bg(ThemeTokens::color(self.0.surface_canvas))
            .flex()
            .items_center()
            .justify_center()
            .child(views::Loading::new(
                "Connecting to Zeal…",
                74.,
                &self.0,
                self.1,
            ))
    }
}

/// Runs the native GPUI desktop application on the calling (main) OS thread.
///
/// Must be called outside any `#[tokio::main]` runtime because GPUI owns the
/// native UI event loop and [`GuiBridge`] owns its own background `tokio` runtime.
pub fn run_gui(opts: GuiLaunchOptions) -> Result<(), GuiError> {
    let open_err: Arc<std::sync::Mutex<Option<GuiError>>> = Arc::new(std::sync::Mutex::new(None));
    let open_err_cb = Arc::clone(&open_err);

    Application::new()
        .with_assets(icons::LucideAssets)
        .run(move |cx: &mut App| {
            fonts::register_bundled_fonts(cx);
            let bounds = Bounds::centered(None, size(px(1080.0), px(760.0)), cx);
            let result = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_background: ThemeTokens::window_background(opts.surface_style),
                    app_id: Some("zeal".into()),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Zeal".into()),
                        appears_transparent: true,
                        traffic_light_position: Some(point(px(12.0), px(12.0))),
                    }),
                    ..Default::default()
                },
                |window, cx| {
                    backdrop::install_window_system_menu(window);
                    let tokens = ThemeTokens::for_mode(opts.theme_mode, opts.surface_style);
                    let reduced = opts.reduced_motion;
                    let error = open_err_cb.clone();
                    let task = cx
                        .background_executor()
                        .spawn(async move { (connect(&opts), opts) });
                    window
                        .spawn(cx, async move |cx| {
                            let (result, opts) = task.await;
                            let _ = cx.update(|window, cx| match result {
                                Ok(bridge) => {
                                    window.replace_root(cx, |window, cx| {
                                        views::ZealGuiApp::new(bridge, &opts, window, cx)
                                    });
                                }
                                Err(err) => {
                                    // Windows cannot start another GPUI event loop after this one exits.
                                    let report = StartupErrorReport::from_gui_error(
                                        &err,
                                        Some(&opts.paths),
                                        opts.log_path,
                                    );
                                    window.replace_root(cx, |window, cx| {
                                        startup_error::StartupErrorView::new(
                                            report,
                                            Some(opts.paths),
                                            window,
                                            cx,
                                        )
                                    });
                                    if let Ok(mut guard) = error.lock() {
                                        *guard = Some(err);
                                    }
                                }
                            });
                        })
                        .detach();
                    cx.new(|_| Connecting(tokens, reduced))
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
