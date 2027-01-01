//! Native OS window backdrop integration for Frosted Glass vs. Solid surfaces.
//!
//! On Windows 11, applies official DWM system backdrop materials (`DWMSBT_TRANSIENTWINDOW`
//! Acrylic for rich frosted glass, `DWMSBT_NONE` for solid) together with
//! `DWMWA_USE_IMMERSIVE_DARK_MODE` and `DwmExtendFrameIntoClientArea` so translucent
//! GPUI surfaces reveal real compositor blur behind the window. Zeal draws its own caption
//! buttons, so the window drops `WS_DLGFRAME`: DWM would draw a second set into that frame.

use crate::theme::{SurfaceStyle, ThemeMode, ThemeTokens};
use gpui::{Window, WindowBackgroundAppearance};

/// Applies the requested surface style, window opacity, and theme polarity to the native window.
pub(crate) fn apply_window_backdrop(
    window: &mut Window,
    surface: SurfaceStyle,
    window_opacity: u8,
    mode: ThemeMode,
) {
    let appearance = if surface == SurfaceStyle::Frosted {
        ThemeTokens::window_background(SurfaceStyle::Frosted)
    } else if window_opacity < 100 {
        WindowBackgroundAppearance::Transparent
    } else {
        ThemeTokens::window_background(SurfaceStyle::Solid)
    };
    window.set_background_appearance(appearance);

    #[cfg(target_os = "windows")]
    apply_windows_dwm_backdrop(window, surface, window_opacity, mode);

    #[cfg(not(target_os = "windows"))]
    let _ = (window_opacity, mode);
}

#[cfg(target_os = "windows")]
fn apply_windows_dwm_backdrop(
    window: &Window,
    surface: SurfaceStyle,
    window_opacity: u8,
    mode: ThemeMode,
) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Dwm::{
        DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
        DWMWA_USE_IMMERSIVE_DARK_MODE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
    };
    use windows_sys::Win32::UI::Controls::MARGINS;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, GetWindowLongPtrW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, WS_DLGFRAME,
    };

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return;
    };
    let hwnd = win32.hwnd.get() as HWND;

    // Windows gives every titled window `WS_CAPTION` (`WS_BORDER | WS_DLGFRAME`), and GPUI
    // cannot ask for one without it. `WS_SYSMENU` stays, for Alt+Space.
    // SAFETY: `hwnd` is a live native Win32 window handle obtained from GPUI, on its thread.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let custom = style & !(WS_DLGFRAME as isize);
        if custom != style {
            SetWindowLongPtrW(hwnd, GWL_STYLE, custom);
            let _ = SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
            );
        }
    }

    let dark_mode: u32 = match mode {
        ThemeMode::Dark => 1,
        ThemeMode::Light => 0,
    };
    // SAFETY: `hwnd` is a live native Win32 window handle obtained from GPUI,
    // and `dark_mode` is a stack-allocated `u32` matching `DWMWA_USE_IMMERSIVE_DARK_MODE`.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&raw const dark_mode).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        );
    }

    match surface {
        SurfaceStyle::Frosted => {
            // Extend DWM sheet of glass across the entire client area so Acrylic blur
            // composites seamlessly behind translucent GPUI surfaces.
            let margins = MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            };
            let acrylic = DWMSBT_TRANSIENTWINDOW as u32;
            let mica = DWMSBT_MAINWINDOW as u32;
            // SAFETY: `hwnd` is a live native Win32 handle; `margins`, `acrylic`, and `mica`
            // are valid stack values with exact byte sizes passed to DWM.
            unsafe {
                let _ = DwmExtendFrameIntoClientArea(hwnd, &raw const margins);
                let hr = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_SYSTEMBACKDROP_TYPE as u32,
                    (&raw const acrylic).cast::<c_void>(),
                    std::mem::size_of::<u32>() as u32,
                );
                if hr != 0 {
                    let _ = DwmSetWindowAttribute(
                        hwnd,
                        DWMWA_SYSTEMBACKDROP_TYPE as u32,
                        (&raw const mica).cast::<c_void>(),
                        std::mem::size_of::<u32>() as u32,
                    );
                }
            }
        }
        SurfaceStyle::Solid => {
            let none = DWMSBT_NONE as u32;
            let margins = MARGINS {
                cxLeftWidth: if window_opacity < 100 { -1 } else { 0 },
                cxRightWidth: if window_opacity < 100 { -1 } else { 0 },
                cyTopHeight: if window_opacity < 100 { -1 } else { 0 },
                cyBottomHeight: if window_opacity < 100 { -1 } else { 0 },
            };
            // SAFETY: `hwnd` is a live native Win32 handle; `none` and `margins` are valid stack values.
            unsafe {
                let _ = DwmExtendFrameIntoClientArea(hwnd, &raw const margins);
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_SYSTEMBACKDROP_TYPE as u32,
                    (&raw const none).cast::<c_void>(),
                    std::mem::size_of::<u32>() as u32,
                );
            }
        }
    }
}
