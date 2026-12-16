"""Live pixel regression on an isolated Windows desktop. Captures are opt-in."""
import ctypes as C
from ctypes import wintypes as W
import hashlib
import os
from pathlib import Path
import time


def verify_pixels(user32, hwnd, child, shown, click, text, wait, traffic_burst):
    from PIL import ImageGrab

    user32.GetClientRect.argtypes = [W.HWND, C.POINTER(W.RECT)]
    user32.ClientToScreen.argtypes = [W.HWND, C.POINTER(W.POINT)]
    user32.GetAncestor.argtypes = [W.HWND, W.UINT]
    user32.GetAncestor.restype = W.HWND
    user32.WindowFromPoint.argtypes = [W.POINT]
    user32.WindowFromPoint.restype = W.HWND
    user32.GetDpiForWindow.argtypes = [W.HWND]
    user32.GetDpiForWindow.restype = W.UINT
    user32.GetParent.argtypes = [W.HWND]
    user32.GetParent.restype = W.HWND
    user32.IsWindowVisible.argtypes = [W.HWND]
    user32.IsWindowVisible.restype = W.BOOL
    callback = C.WINFUNCTYPE(W.BOOL, W.HWND, W.LPARAM)
    user32.EnumChildWindows.argtypes = [W.HWND, callback, W.LPARAM]

    def box(window):
        rect, origin = W.RECT(), W.POINT()
        assert user32.GetClientRect(window, C.byref(rect))
        assert user32.ClientToScreen(window, C.byref(origin))
        return (origin.x, origin.y, origin.x + rect.right, origin.y + rect.bottom)

    def frame():
        bounds = box(hwnd)
        # A menu can cover the navigation rail while leaving the center visible.
        for x in (bounds[0] + 4, (bounds[0] + bounds[2]) // 2, bounds[2] - 5):
            for y in (bounds[1] + 10, (bounds[1] + bounds[3]) // 2, bounds[3] - 5):
                point = W.POINT(x, y)
                assert user32.GetAncestor(user32.WindowFromPoint(point), 2) == hwnd, \
                    'test client is covered or extends beyond the desktop'
        return ImageGrab.grab(bbox=bounds), bounds

    def fill(image, bounds, i):
        x, y, right, bottom = box(child(hwnd, i))
        return image.getpixel((x - bounds[0] + (right - x) * 7 // 8, (y + bottom) // 2 - bounds[1]))

    def selected(active):
        image, bounds = frame()
        surface = image.getpixel((4, 10))
        tabs = {i: fill(image, bounds, i) for i in range(501, 506) if shown(i)}
        return active in tabs and [i for i, color in tabs.items() if color != surface] == [active]

    def confirm(active):
        wait(lambda: selected(active), f'only sidebar button {active} may have the accent fill')
        bounds = box(hwnd)
        controls = []
        @callback
        def inspect(window, _):
            if user32.GetParent(window) == hwnd and user32.IsWindowVisible(window):
                controls.append(box(window))
            return True
        user32.EnumChildWindows(hwnd, inspect, 0)
        for left, top, right, bottom in controls:
            assert bounds[0] <= left < right <= bounds[2] and \
                bounds[1] <= top < bottom <= bounds[3], 'visible control extends beyond the client'

    def trace():
        image, bounds = frame()
        title, footer = box(child(hwnd, 417)), box(child(hwnd, 302))
        assert title[3] < footer[1], 'traffic graph must have visible space'
        return image.crop((title[0] - bounds[0], title[3] - bounds[1],
                           title[2] - bounds[0], footer[1] - bounds[1])).tobytes()

    def idle():
        time.sleep(.35)  # let the focus and navigation paints finish
        baseline = hashlib.sha256(frame()[0].tobytes()).digest()
        start = time.monotonic()
        count = 0
        while time.monotonic() - start < 7:
            assert hashlib.sha256(frame()[0].tobytes()).digest() == baseline, 'idle client pixels changed'
            count += 1
            time.sleep(.08)
        return count

    for tab in (501, 502, 503, 504, 505, 502, 501):
        click(tab)
        confirm(tab)
    wait(lambda: '/s' in text(309) and '/s' in text(310), 'connected dashboard sampled traffic')
    assert box(child(hwnd, 120))[3] <= box(child(hwnd, 301))[1]
    assert box(child(hwnd, 301))[2] <= box(child(hwnd, 101))[0]
    counts = {'dashboard': idle()}
    old_totals, old_trace = (text(311), text(312)), trace()
    traffic_burst()
    wait(lambda: all(old != text(i) for old, i in zip(old_totals, (311, 312))) and
         trace() != old_trace, 'real traffic updates both totals and the graph')
    confirm(501)
    if os.environ.get('PASSGO_PREVIEW_DASHBOARD') == '1':
        output = Path(__file__).resolve().parents[1] / '.local/reports/windows-preview'
        output.mkdir(parents=True, exist_ok=True)
        frame()[0].save(output / 'dashboard.png')
    click(504)
    confirm(504)
    counts['connections'] = idle()
    click(505)
    click(121)
    click(123)
    assert not shown(504) and text(307) == '连接'
    confirm(505)
    click(505)
    click(121)
    for _ in range(2):  # explicit light, then dark
        click(122)
        for tab in (502, 503, 504, 501, 505):
            click(tab)
            confirm(tab)
    click(122)  # reset the ephemeral theme for the shared native-control checks
    click(501)
    return {'single_active_tab': True, 'nested_connections_uses_tools': True,
            'light_and_dark': True, 'traffic_updates_totals_and_graph': True,
            'dpi': user32.GetDpiForWindow(hwnd), 'visible_controls_within_client': True,
            'idle_seconds_per_page': 7, 'identical_client_samples': counts}
