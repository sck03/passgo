"""Validate the real GPUI window and independent daemon; run on an isolated desktop.

Opt in to real caption clicks only on an isolated desktop. This smoke keeps
the original live TCP stream open across UI closure and never changes host networking.
"""
import ctypes as C
from ctypes import wintypes as W
import subprocess
import time
import os
from process_metrics import sample


def window_geometry(hwnd):
    """Check the visible native frame in physical pixels, including the titlebar."""
    user = C.WinDLL('user32', use_last_error=True)
    user.SetThreadDpiAwarenessContext.argtypes = [W.HANDLE]
    user.SetThreadDpiAwarenessContext.restype = W.HANDLE
    user.MonitorFromWindow.argtypes = [W.HWND, W.DWORD]
    user.MonitorFromWindow.restype = W.HANDLE
    user.GetDpiForWindow.argtypes = [W.HWND]
    user.GetMonitorInfoW.argtypes = [W.HANDLE, C.c_void_p]
    class Monitor(C.Structure):
        _fields_ = [('size', W.DWORD), ('monitor', W.RECT), ('work', W.RECT), ('flags', W.DWORD)]
    dwm = C.WinDLL('dwmapi')
    dwm.DwmGetWindowAttribute.argtypes = [W.HWND, W.DWORD, C.c_void_p, W.DWORD]
    previous = user.SetThreadDpiAwarenessContext(W.HANDLE(-4))
    try:
        frame, monitor = W.RECT(), Monitor()
        monitor.size = C.sizeof(monitor)
        assert user.GetMonitorInfoW(user.MonitorFromWindow(hwnd, 2), C.byref(monitor)), 'No monitor work area'
        assert dwm.DwmGetWindowAttribute(hwnd, 9, C.byref(frame), C.sizeof(frame)) == 0, 'No visible native frame'
        work = monitor.work
        assert work.left <= frame.left < frame.right <= work.right, 'Window exceeds work area width'
        assert work.top <= frame.top < frame.bottom <= work.bottom, 'Window overlaps work area edge or taskbar'
        rect = lambda value: [value.left, value.top, value.right, value.bottom]
        return {'frame': rect(frame), 'work_area': rect(work), 'dpi': user.GetDpiForWindow(hwnd)}
    finally:
        if previous:
            user.SetThreadDpiAwarenessContext(previous)


def exercise_caption(user, hwnd, pid):
    """Exercise the GPUI caption with real pointer input on an isolated desktop."""
    user.WindowFromPoint.argtypes = [W.POINT]
    user.WindowFromPoint.restype = W.HWND
    user.GetForegroundWindow.restype = W.HWND
    user.IsZoomed.argtypes = user.IsIconic.argtypes = [W.HWND]
    user.ShowWindow.argtypes = [W.HWND, C.c_int]
    user.GetClientRect.argtypes = [W.HWND, C.POINTER(W.RECT)]
    user.ClientToScreen.argtypes = [W.HWND, C.POINTER(W.POINT)]

    def wait_for(condition, operation):
        deadline = time.monotonic() + 4
        while not condition():
            if time.monotonic() >= deadline:
                raise AssertionError(f'Caption action failed: {operation}')
            time.sleep(.05)
        time.sleep(.25)  # Allow the native window animation to settle.

    def check_target(point):
        owner = W.DWORD()
        user.GetWindowThreadProcessId(hwnd, C.byref(owner))
        if owner.value != pid or user.GetForegroundWindow() != hwnd or user.WindowFromPoint(point) != hwnd:
            raise RuntimeError('Refusing input outside the isolated GPUI test window')

    def move(column, *, below=False, immediate=False):
        # Controls are 46 logical pixels wide in a 36-pixel client titlebar.
        frame = W.RECT()
        if not user.GetClientRect(hwnd, C.byref(frame)):
            raise RuntimeError('Missing GPUI client area')
        scale = user.GetDpiForWindow(hwnd) / 96
        point = W.POINT(frame.right - round((column + .5) * 46 * scale), round((90 if below else 18) * scale))
        if not user.ClientToScreen(hwnd, C.byref(point)):
            raise RuntimeError('Cannot locate GPUI caption')
        check_target(point)
        if not user.SetCursorPos(point.x, point.y):
            raise RuntimeError('Cannot position test pointer')
        if not immediate:
            time.sleep(.08)
        pos = W.POINT()
        if not user.GetCursorPos(C.byref(pos)) or (pos.x, pos.y) != (point.x, point.y):
            raise RuntimeError('Caption target changed')
        check_target(pos)

    def click(column, *, cancel=False, immediate=False):
        move(column, immediate=immediate)
        user.mouse_event(2, 0, 0, 0, 0)
        try:
            if cancel:
                move(column, below=True)
        finally:
            user.mouse_event(4, 0, 0, 0, 0)

    previous = user.SetThreadDpiAwarenessContext(W.HANDLE(-4))
    try:
        wait_for(lambda: user.GetForegroundWindow() == hwnd, 'focus')
        original = window_geometry(hwnd)
        click(0, cancel=True)
        for cycle in range(2):
            move(4)  # Cross from the draggable title into the client buttons.
            click(1, immediate=cycle == 1)
            wait_for(lambda: user.IsZoomed(hwnd), f'maximize {cycle + 1}')
            click(1)
            wait_for(lambda: not user.IsZoomed(hwnd), f'restore {cycle + 1}')
            assert window_geometry(hwnd) == original, 'Restore changed the original frame'
        click(2)
        wait_for(lambda: user.IsIconic(hwnd), 'minimize')
        user.ShowWindow(hwnd, 9)  # SW_RESTORE
        wait_for(lambda: not user.IsIconic(hwnd) and user.GetForegroundWindow() == hwnd, 'unminimize')
        assert window_geometry(hwnd) == original, 'Unminimize changed the original frame'
        click(0)
    finally:
        if previous:
            user.SetThreadDpiAwarenessContext(previous)


def verify(gui, cwd, env, endpoint, control, traffic_burst=None, *, mouse=False):
    user = C.WinDLL('user32', use_last_error=True)
    callback = C.WINFUNCTYPE(W.BOOL, W.HWND, W.LPARAM)
    user.EnumWindows.argtypes = [callback, W.LPARAM]
    user.GetWindowThreadProcessId.argtypes = [W.HWND, C.POINTER(W.DWORD)]
    user.GetClassNameW.argtypes = [W.HWND, W.LPWSTR, C.c_int]
    user.SendMessageTimeoutW.argtypes = [W.HWND, W.UINT, W.WPARAM, W.LPARAM, W.UINT, W.UINT, C.POINTER(C.c_size_t)]
    user.SendMessageTimeoutW.restype = C.c_size_t
    user.PostMessageW.argtypes = [W.HWND, W.UINT, W.WPARAM, W.LPARAM]
    before = control('status')
    proc = subprocess.Popen([gui, '--endpoint', endpoint], cwd=cwd, env=env, creationflags=subprocess.CREATE_NO_WINDOW)
    try:
        deadline = time.monotonic() + 15
        hwnd = None
        while time.monotonic() < deadline:
            windows = []
            @callback
            def inspect(handle, _):
                pid, name = W.DWORD(), C.create_unicode_buffer(128)
                user.GetWindowThreadProcessId(handle, C.byref(pid))
                if pid.value == proc.pid and user.GetClassNameW(handle, name, len(name)) and name.value == 'Zed::Window':
                    windows.append(handle)
                return True
            user.EnumWindows(inspect, 0)
            if windows:
                hwnd = windows[0]
                break
            if proc.poll() is not None:
                raise AssertionError('GPUI exited before creating a window')
            time.sleep(.05)
        assert hwnd is not None, 'GPUI window did not become ready'
        result = C.c_size_t()
        assert user.SendMessageTimeoutW(hwnd, 0, 0, 0, 2, 2000, C.byref(result)), 'GPUI window is unresponsive'
        geometry = window_geometry(hwnd)
        if traffic_burst:
            traffic_burst()
        metrics = sample(proc.pid)
        # Optional bounded review interval, only for a human/Anode canvas check.
        time.sleep(min(60, max(0, int(os.environ.get('PASSGO_UI_REVIEW_SECONDS', '0')))))
        if mouse:
            exercise_caption(user, hwnd, proc.pid)
        else:
            assert user.PostMessageW(hwnd, 0x10, 0, 0), 'UI close request failed'
        proc.wait(timeout=10)
        assert proc.returncode == 0, 'GPUI did not close cleanly'
        after = control('status')
        assert after['instance'] == before['instance'] and after['running'], 'UI closure changed the daemon'
        if traffic_burst:
            traffic_burst()
        return {'gpui_window': True, 'responsive': True, 'clean_close': True, 'caption_clicks': mouse, 'daemon_preserved': True, 'geometry': geometry, 'ui_resources': metrics, 'canvas_pixels': 'checked separately'}
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=5)
