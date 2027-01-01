//! Native OS window backdrop integration for Frosted Glass vs. Solid surfaces.
//!
//! On Windows 11, applies the DWM system backdrop (`DWMSBT_TRANSIENTWINDOW` Acrylic for frosted
//! glass, `DWMSBT_NONE` for solid) together with `DWMWA_USE_IMMERSIVE_DARK_MODE`, so translucent
//! GPUI surfaces reveal real compositor blur behind the window. The DWM frame is not extended
//! into the client area: DWM would draw its own caption buttons behind Zeal's. `WS_CAPTION`
//! stays, because Windows animates minimize, maximize and restore only with it.

use crate::theme::{SurfaceStyle, ThemeMode, ThemeTokens};
use gpui::{Window, WindowBackgroundAppearance};

/// Applies the requested surface style, window opacity, and theme polarity to the native window.
pub(crate) fn apply_window_backdrop(
    window: &mut Window,
    surface: SurfaceStyle,
    window_opacity: u8,
    mode: ThemeMode,
) {
    #[cfg(target_os = "windows")]
    let system_backdrop = apply_windows_dwm_backdrop(window, surface, mode);
    #[cfg(not(target_os = "windows"))]
    let system_backdrop = {
        let _ = mode;
        false
    };
    window.set_background_appearance(background_appearance(
        surface,
        window_opacity,
        system_backdrop,
    ));
}

/// `system_backdrop` is whether the OS already draws the frosted material.
fn background_appearance(
    surface: SurfaceStyle,
    window_opacity: u8,
    system_backdrop: bool,
) -> WindowBackgroundAppearance {
    match surface {
        // GPUI blurs with an older accent, which would hide the DWM backdrop behind flat grey.
        SurfaceStyle::Frosted if system_backdrop => WindowBackgroundAppearance::Opaque,
        SurfaceStyle::Solid if window_opacity < 100 => WindowBackgroundAppearance::Transparent,
        _ => ThemeTokens::window_background(surface),
    }
}

/// Returns whether Windows took the backdrop. Before Windows 11 22H2 it does not.
#[cfg(target_os = "windows")]
fn apply_windows_dwm_backdrop(window: &Window, surface: SurfaceStyle, mode: ThemeMode) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Dwm::{
        DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
        DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
    };

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return false;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return false;
    };
    let hwnd = win32.hwnd.get() as HWND;
    let set = |attribute: i32, value: u32| {
        // SAFETY: `hwnd` is a live native Win32 window handle obtained from GPUI, and both
        // attributes used here take a `u32`, which outlives the call.
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                attribute as u32,
                (&raw const value).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            ) == 0
        }
    };

    set(
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        u32::from(mode == ThemeMode::Dark),
    );
    let backdrop = match surface {
        SurfaceStyle::Frosted => DWMSBT_TRANSIENTWINDOW,
        SurfaceStyle::Solid => DWMSBT_NONE,
    };
    set(DWMWA_SYSTEMBACKDROP_TYPE, backdrop as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_system_backdrop_replaces_the_blur_of_gpui() {
        let frosted = |system| background_appearance(SurfaceStyle::Frosted, 60, system);
        assert_eq!(frosted(true), WindowBackgroundAppearance::Opaque);
        assert_eq!(frosted(false), WindowBackgroundAppearance::Blurred);

        let solid = |opacity| background_appearance(SurfaceStyle::Solid, opacity, true);
        assert_eq!(solid(60), WindowBackgroundAppearance::Transparent);
        assert_eq!(solid(100), WindowBackgroundAppearance::Opaque);
    }
}
