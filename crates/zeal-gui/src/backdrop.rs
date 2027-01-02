//! Native OS window integration: Frosted Glass vs. Solid backdrop and Windows
//! system-menu (`Alt+Space`) forwarding.
//!
//! On Windows 11, applies the DWM system backdrop (`DWMSBT_TRANSIENTWINDOW` Acrylic for frosted
//! glass, `DWMSBT_NONE` for solid) together with `DWMWA_USE_IMMERSIVE_DARK_MODE`, so translucent
//! GPUI surfaces reveal real compositor blur behind the window. The DWM frame is not extended
//! into the client area: DWM would draw its own caption buttons behind Zeal's. `WS_CAPTION`
//! stays, because Windows animates minimize, maximize and restore only with it.
//!
//! GPUI 0.2.2's Windows message loop dispatches `WM_SYSKEYDOWN` without calling
//! `TranslateMessage`, so `WM_SYSCHAR(' ')` and `WM_SYSCOMMAND(SC_KEYMENU, ' ')` are never
//! generated for `Alt+Space`. A lightweight window subclass restores `Alt+Space` without
//! interfering with `Alt+F4`, other `Alt` shortcuts, or custom title-bar hit testing.

use crate::theme::{SurfaceStyle, ThemeMode, ThemeTokens};
use gpui::{Window, WindowBackgroundAppearance};

/// Installs native window system-menu handling (`Alt+Space` on Windows).
pub(crate) fn install_window_system_menu(window: &Window) {
    #[cfg(target_os = "windows")]
    install_windows_system_menu_subclass(window);
    #[cfg(not(target_os = "windows"))]
    let _ = window;
}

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

#[cfg(any(target_os = "windows", test))]
const VK_SPACE_CODE: usize = 0x20;
#[cfg(any(target_os = "windows", test))]
const KEY_CONTEXT_ALT_BIT: isize = 1 << 29;
#[cfg(any(target_os = "windows", test))]
const KEY_PREV_DOWN_BIT: isize = 1 << 30;
#[cfg(any(target_os = "windows", test))]
const SC_KEYMENU_CODE: usize = 0xF100;
#[cfg(any(target_os = "windows", test))]
const SYSCOMMAND_MASK: usize = 0xFFF0;

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AltSpaceKeyAction {
    PassThrough,
    OpenSystemMenu,
    ConsumeRepeat,
}

#[cfg(any(target_os = "windows", test))]
fn classify_alt_space_syskeydown(
    wparam: usize,
    lparam: isize,
    ctrl_down: bool,
    shift_down: bool,
    win_down: bool,
) -> AltSpaceKeyAction {
    if wparam != VK_SPACE_CODE
        || (lparam & KEY_CONTEXT_ALT_BIT) == 0
        || ctrl_down
        || shift_down
        || win_down
    {
        return AltSpaceKeyAction::PassThrough;
    }
    if (lparam & KEY_PREV_DOWN_BIT) != 0 {
        AltSpaceKeyAction::ConsumeRepeat
    } else {
        AltSpaceKeyAction::OpenSystemMenu
    }
}

#[cfg(any(target_os = "windows", test))]
fn is_space_keymenu_syscommand(wparam: usize, lparam: isize) -> bool {
    (wparam & SYSCOMMAND_MASK) == SC_KEYMENU_CODE && lparam == (' ' as isize)
}

#[cfg(target_os = "windows")]
const SYSTEM_MENU_SUBCLASS_ID: usize = 0x5A45_414C;

#[cfg(target_os = "windows")]
fn install_windows_system_menu_subclass(window: &Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::Shell::SetWindowSubclass;

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return;
    };
    let hwnd = win32.hwnd.get() as HWND;
    // SAFETY: `hwnd` is a live native Win32 window handle obtained from GPUI on its UI thread,
    // `system_menu_subclass_proc` has the exact `SUBCLASSPROC` ABI, and `SetWindowSubclass`
    // replaces any existing entry with the same `(proc, id)` pair.
    unsafe {
        let _ = SetWindowSubclass(
            hwnd,
            Some(system_menu_subclass_proc),
            SYSTEM_MENU_SUBCLASS_ID,
            0,
        );
    }
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn system_menu_subclass_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
    uid_subclass: usize,
    _dw_ref_data: usize,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, VK_CONTROL, VK_LWIN, VK_RWIN, VK_SHIFT,
    };
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, PostMessageW, SC_KEYMENU, WM_NCDESTROY, WM_SYSCOMMAND, WM_SYSKEYDOWN,
    };

    match msg {
        WM_SYSKEYDOWN => {
            // SAFETY: `GetKeyState` reads the calling UI thread's message-synchronized key state.
            let (ctrl_down, shift_down, win_down) = unsafe {
                (
                    GetKeyState(i32::from(VK_CONTROL)) < 0,
                    GetKeyState(i32::from(VK_SHIFT)) < 0,
                    GetKeyState(i32::from(VK_LWIN)) < 0 || GetKeyState(i32::from(VK_RWIN)) < 0,
                )
            };
            match classify_alt_space_syskeydown(wparam, lparam, ctrl_down, shift_down, win_down) {
                AltSpaceKeyAction::OpenSystemMenu => {
                    // SAFETY: `hwnd` is the live subclassed window handle on its UI thread.
                    unsafe {
                        let _ =
                            PostMessageW(hwnd, WM_SYSCOMMAND, SC_KEYMENU as usize, ' ' as isize);
                    }
                    return 0;
                }
                AltSpaceKeyAction::ConsumeRepeat => return 0,
                AltSpaceKeyAction::PassThrough => {}
            }
        }
        WM_SYSCOMMAND if is_space_keymenu_syscommand(wparam, lparam) => {
            // Call `DefWindowProcW` directly so GPUI's `handle_system_command` cannot swallow
            // `SC_KEYMENU` when an earlier handled `Alt` shortcut left `system_key_handled` set.
            // SAFETY: `hwnd` is the live subclassed window handle on its UI thread.
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        WM_NCDESTROY => {
            // SAFETY: Removing our own subclass on `WM_NCDESTROY` is the documented Win32 cleanup.
            unsafe {
                let _ = RemoveWindowSubclass(hwnd, Some(system_menu_subclass_proc), uid_subclass);
            }
        }
        _ => {}
    }

    // SAFETY: Forwarding unhandled messages to `DefSubclassProc` preserves GPUI's window proc.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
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

    #[test]
    fn alt_space_syskeydown_opens_system_menu_and_ignores_other_keys_and_modifiers() {
        assert_eq!(
            classify_alt_space_syskeydown(VK_SPACE_CODE, KEY_CONTEXT_ALT_BIT, false, false, false),
            AltSpaceKeyAction::OpenSystemMenu
        );
        assert_eq!(
            classify_alt_space_syskeydown(
                VK_SPACE_CODE,
                KEY_CONTEXT_ALT_BIT | KEY_PREV_DOWN_BIT,
                false,
                false,
                false
            ),
            AltSpaceKeyAction::ConsumeRepeat
        );

        // Alt+F4 and other Alt shortcuts pass through to GPUI / DefWindowProcW.
        const VK_F4_CODE: usize = 0x73;
        assert_eq!(
            classify_alt_space_syskeydown(VK_F4_CODE, KEY_CONTEXT_ALT_BIT, false, false, false),
            AltSpaceKeyAction::PassThrough
        );
        // Missing Alt context bit (e.g. unfocused WM_SYSKEYDOWN) passes through.
        assert_eq!(
            classify_alt_space_syskeydown(VK_SPACE_CODE, 0, false, false, false),
            AltSpaceKeyAction::PassThrough
        );
        // Extra modifiers (Ctrl+Alt+Space, Shift+Alt+Space, Win+Alt+Space) pass through.
        assert_eq!(
            classify_alt_space_syskeydown(VK_SPACE_CODE, KEY_CONTEXT_ALT_BIT, true, false, false),
            AltSpaceKeyAction::PassThrough
        );
        assert_eq!(
            classify_alt_space_syskeydown(VK_SPACE_CODE, KEY_CONTEXT_ALT_BIT, false, true, false),
            AltSpaceKeyAction::PassThrough
        );
        assert_eq!(
            classify_alt_space_syskeydown(VK_SPACE_CODE, KEY_CONTEXT_ALT_BIT, false, false, true),
            AltSpaceKeyAction::PassThrough
        );
    }

    #[test]
    fn space_keymenu_syscommand_matches_only_alt_space_menu_activation() {
        assert!(is_space_keymenu_syscommand(SC_KEYMENU_CODE, ' ' as isize));
        // Low 4 bits of WM_SYSCOMMAND wParam are reserved for Windows internal use.
        assert!(is_space_keymenu_syscommand(
            SC_KEYMENU_CODE | 0x0002,
            ' ' as isize
        ));
        // Bare Alt release (`lParam == 0`) or other mnemonics stay with GPUI.
        assert!(!is_space_keymenu_syscommand(SC_KEYMENU_CODE, 0));
        assert!(!is_space_keymenu_syscommand(SC_KEYMENU_CODE, 'f' as isize));
        // Other system commands (e.g. SC_CLOSE = 0xF060) stay with GPUI.
        assert!(!is_space_keymenu_syscommand(0xF060, ' ' as isize));
    }
}
