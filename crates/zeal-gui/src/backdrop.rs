//! Native OS window backdrop integration (Windows 11 DWM Acrylic frosted glass).

use crate::theme::{SurfaceStyle, ThemeMode};
use gpui::{Window, WindowBackgroundAppearance};

/// Returns the initial GPUI [`WindowBackgroundAppearance`] to pass in `WindowOptions`.
///
/// On Windows, opening with `Transparent` ensures GPUI creates a
/// `DXGI_ALPHA_MODE_PREMULTIPLIED` DirectComposition swapchain so toggling
/// between `Solid` and `Frosted` works live without restarting the app.
#[must_use]
pub const fn initial_window_background(surface: SurfaceStyle) -> WindowBackgroundAppearance {
    #[cfg(target_os = "windows")]
    {
        let _ = surface;
        WindowBackgroundAppearance::Transparent
    }
    #[cfg(not(target_os = "windows"))]
    {
        crate::theme::ThemeTokens::window_background(surface)
    }
}

/// Applies the requested `surface` and `mode` to the native OS window backdrop.
pub fn apply_window_backdrop(window: &mut Window, surface: SurfaceStyle, mode: ThemeMode) {
    #[cfg(target_os = "windows")]
    {
        // Clear any legacy SetWindowCompositionAttribute accent policy so it never
        // fights with Windows 11's native DWMWA_SYSTEMBACKDROP_TYPE compositor.
        window.set_background_appearance(WindowBackgroundAppearance::Opaque);
        apply_windows_dwm_backdrop(window, surface, mode);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = mode;
        window.set_background_appearance(crate::theme::ThemeTokens::window_background(surface));
    }
}

#[cfg(target_os = "windows")]
fn apply_windows_dwm_backdrop(window: &Window, surface: SurfaceStyle, mode: ThemeMode) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ffi::c_void;

    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const DWMWA_SYSTEMBACKDROP_TYPE: u32 = 38;
    const DWMSBT_NONE: u32 = 1;
    const DWMSBT_MAINWINDOW: u32 = 2; // Mica fallback
    const DWMSBT_TRANSIENTWINDOW: u32 = 3; // Rich Acrylic frosted glass

    #[repr(C)]
    struct Margins {
        cx_left_width: i32,
        cx_right_width: i32,
        cy_top_height: i32,
        cy_bottom_height: i32,
    }

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut c_void,
            dw_attribute: u32,
            pv_attribute: *const c_void,
            cb_attribute: u32,
        ) -> i32;
        fn DwmExtendFrameIntoClientArea(hwnd: *mut c_void, p_mar_inset: *const Margins) -> i32;
    }

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return;
    };
    let hwnd = win32.hwnd.get() as *mut c_void;

    let dark_mode: i32 = match mode {
        ThemeMode::Dark => 1,
        ThemeMode::Light => 0,
    };

    // SAFETY: `hwnd` is a valid Win32 window handle owned by GPUI for the duration
    // of this synchronous call, and attribute pointers reference stack-allocated
    // POD values of matching `cb_attribute` byte sizes.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark_mode).cast::<c_void>(),
            std::mem::size_of::<i32>() as u32,
        );

        match surface {
            SurfaceStyle::Frosted => {
                let margins = Margins {
                    cx_left_width: -1,
                    cx_right_width: -1,
                    cy_top_height: -1,
                    cy_bottom_height: -1,
                };
                let _ = DwmExtendFrameIntoClientArea(hwnd, &raw const margins);

                let acrylic = DWMSBT_TRANSIENTWINDOW;
                let hr = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_SYSTEMBACKDROP_TYPE,
                    (&raw const acrylic).cast::<c_void>(),
                    std::mem::size_of::<u32>() as u32,
                );
                if hr != 0 {
                    let mica = DWMSBT_MAINWINDOW;
                    let _ = DwmSetWindowAttribute(
                        hwnd,
                        DWMWA_SYSTEMBACKDROP_TYPE,
                        (&raw const mica).cast::<c_void>(),
                        std::mem::size_of::<u32>() as u32,
                    );
                }
            }
            SurfaceStyle::Solid => {
                let none = DWMSBT_NONE;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_SYSTEMBACKDROP_TYPE,
                    (&raw const none).cast::<c_void>(),
                    std::mem::size_of::<u32>() as u32,
                );
            }
        }
    }
}
