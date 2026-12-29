//! GPUI's Windows zoom operation can only maximize a visible window.
#![cfg(windows)]

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{IsZoomed, SW_MAXIMIZE, SW_RESTORE, ShowWindowAsync},
};

/// Toggle the actual window, leaving placement and restore bounds to Windows.
pub fn toggle_maximize(window: &impl HasWindowHandle) {
    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let hwnd = handle.hwnd.get() as HWND;
    // SAFETY: the borrowed window is live on the UI thread. No pointer or
    // callback is retained. Queue the change outside GPUI's click dispatch.
    unsafe {
        let command = if IsZoomed(hwnd) != 0 {
            SW_RESTORE
        } else {
            SW_MAXIMIZE
        };
        ShowWindowAsync(hwnd, command);
    }
}
