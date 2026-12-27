"""Validate the real GPUI window and independent daemon; run on an isolated desktop.

Canvas input and theme pixels are checked separately with Anode. This smoke keeps
the original live TCP stream open across UI closure and never changes host networking.
"""
import ctypes as C
from ctypes import wintypes as W
import subprocess
import time
import os
from process_metrics import sample


def verify(gui, cwd, env, endpoint, control, traffic_burst=None):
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
        if traffic_burst:
            traffic_burst()
        metrics = sample(proc.pid)
        # Optional bounded review interval, only for a human/Anode canvas check.
        time.sleep(min(60, max(0, int(os.environ.get('PASSGO_UI_REVIEW_SECONDS', '0')))))
        assert user.PostMessageW(hwnd, 0x10, 0, 0), 'UI close request failed'
        proc.wait(timeout=10)
        assert proc.returncode == 0, 'GPUI did not close cleanly'
        after = control('status')
        assert after['instance'] == before['instance'] and after['running'], 'UI closure changed the daemon'
        if traffic_burst:
            traffic_burst()
        return {'gpui_window': True, 'responsive': True, 'clean_close': True, 'daemon_preserved': True, 'ui_resources': metrics, 'canvas_pixels': 'checked separately'}
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=5)
