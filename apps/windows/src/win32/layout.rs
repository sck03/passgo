//! Shared monitor bounds for native editor windows.
use super::*;

pub(super) unsafe fn work_area(h: HWND) -> RECT {
    unsafe {
        let mut monitor: MONITORINFO = std::mem::zeroed();
        monitor.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut monitor);
        monitor.rcWork
    }
}
