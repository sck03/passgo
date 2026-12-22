"""Exercise the release GUI via its native controls on a disposable daemon.

The default run stays hidden. Opt in to pixel checks on an isolated desktop via
local_smoke.py --visible-ui. Only address controls owned by our test process.
"""
import ctypes as C
from ctypes import wintypes as W
import subprocess
import time


def verify(gui, cwd, env, endpoint, control, traffic_burst=None):
    u = C.WinDLL('user32', use_last_error=True)
    def api(name, result, *args):
        fn = getattr(u, name)
        fn.restype, fn.argtypes = result, args
        return fn

    callback = C.WINFUNCTYPE(W.BOOL, W.HWND, W.LPARAM)
    enum = api('EnumWindows', W.BOOL, callback, W.LPARAM)
    owner = api('GetWindowThreadProcessId', W.DWORD, W.HWND, C.POINTER(W.DWORD))
    classname = api('GetClassNameW', C.c_int, W.HWND, W.LPWSTR, C.c_int)
    child = api('GetDlgItem', W.HWND, W.HWND, C.c_int)
    style = api('GetWindowLongW', W.LONG, W.HWND, C.c_int)
    send = api('SendMessageTimeoutW', C.c_size_t, W.HWND, W.UINT, W.WPARAM, W.LPARAM,
               W.UINT, W.UINT, C.POINTER(C.c_size_t))

    def msg(hwnd, message, w=0, l=0):
        result = C.c_size_t()
        if not send(hwnd, message, w, l, 2, 2000, C.byref(result)):
            raise OSError('release GUI did not respond to a native message')
        return result.value

    def wait(check, description):
        deadline = time.monotonic() + 6
        while time.monotonic() < deadline:
            value = check()
            if value:
                return value
            time.sleep(.04)
        raise AssertionError(description)

    window_flag = '--temporary-ui' if traffic_burst else '--test-window'
    proc = subprocess.Popen([gui, window_flag, '--endpoint', endpoint], cwd=cwd, env=env,
                            creationflags=subprocess.CREATE_NO_WINDOW)
    try:
        def window():
            found = []
            @callback
            def inspect(hwnd, _):
                pid = W.DWORD()
                owner(hwnd, C.byref(pid))
                if pid.value == proc.pid:
                    name = C.create_unicode_buffer(64)
                    if classname(hwnd, name, len(name)) and name.value == 'PassGoDesktop' and \
                            child(hwnd, 301):
                        found.append(hwnd)
                return True
            enum(inspect, 0)
            return next(iter(found), None)

        hwnd = wait(window, 'native main window missing')
        def text(i):
            buf = C.create_unicode_buffer(512)
            msg(child(hwnd, i), 0x000d, len(buf), C.addressof(buf))  # WM_GETTEXT
            return buf.value
        def shown(i):
            return bool(style(child(hwnd, i), -16) & 0x10000000)
        def click(i):
            assert shown(i), f'control {i} is on a hidden page'
            msg(child(hwnd, i), 0x00f5)  # BM_CLICK
        def select(i, n):
            msg(child(hwnd, i), 0x014e, n)  # CB_SETCURSEL
            msg(hwnd, 0x0111, i | (1 << 16), child(hwnd, i))  # CBN_SELCHANGE
        def edit(i, value):
            buf = C.create_unicode_buffer(value)
            msg(child(hwnd, i), 0x000c, 0, C.addressof(buf))  # WM_SETTEXT / EN_CHANGE

        wait(lambda: text(301) == '代理已启动', 'initial daemon snapshot')
        assert shown(101) and not shown(202) and not shown(208)
        visual = None
        if traffic_burst:
            from win32_visual import verify_pixels
            dpi_context = api('SetThreadDpiAwarenessContext', C.c_void_p, C.c_void_p)
            previous = dpi_context(C.c_void_p(-4))  # per-monitor v2, same pixels as ImageGrab
            if not previous:
                raise C.WinError(C.get_last_error())
            try:
                # A background desktop may have an existing topmost window or
                # tray popup. Place only this owned test window on its screen.
                position = api('SetWindowPos', W.BOOL, W.HWND, W.HWND,
                               C.c_int, C.c_int, C.c_int, C.c_int, W.UINT)
                get_dpi = api('GetDpiForWindow', W.UINT, W.HWND)
                dpi = get_dpi(hwnd)
                width = min(1152 * dpi // 96, u.GetSystemMetrics(0) - 80)
                height = min(864 * dpi // 96, u.GetSystemMetrics(1) - 80)
                assert position(hwnd, -1, 20, 20, width, height, 0x0040)
                visual = verify_pixels(u, hwnd, child, shown, click, text, wait, traffic_burst)
            finally:
                dpi_context(previous)
        for page, heading, field in [(502, '代理', 202), (503, '配置', 201),
                                     (504, '连接', 208), (505, '工具', 209)]:
            click(page)
            assert text(307) == heading and shown(field) and not shown(101)
        click(109)
        assert shown(132) and shown(133) and '诊断详情' in text(307)
        report_class=C.create_unicode_buffer(64)
        assert classname(child(hwnd,132),report_class,len(report_class)) and report_class.value=='Edit'
        assert child(hwnd,128)!=child(hwnd,132),'memory action and report must have distinct native identities'
        assert style(child(hwnd, 132), -16) & 0x00200804 == 0x00200804  # scroll, read-only, multiline
        assert msg(child(hwnd, 132), 0x000e) > 512
        click(133)
        assert shown(109) and not shown(132) and text(307) == '工具'
        click(121)  # move Connections into Tools
        assert not shown(504)
        click(123)
        assert text(307) == '连接' and shown(208)
        click(505)
        click(121)
        assert shown(504)
        click(122)
        click(122)
        assert '深色' in text(122)
        edit(210, '12.5')  # Keep an unsaved Tools draft while editing other groups.
        click(502)
        before = control('status')
        for group, member, apply in [(203, 202, 107), (205, 204, 105)]:
            chosen = msg(child(hwnd, member), 0x0147)
            if member == 204:
                chosen = (chosen + 1) % 3
                select(member, chosen)
            select(group, 2)  # URLTest, no test URL in this fixture
            click(apply)
            wait(lambda: msg(child(hwnd, group), 0x0147) == 2 and 'URL' in text(302),
                 'daemon refusal must preserve the draft and explain why')
            assert msg(child(hwnd, member), 0x0147) == chosen
            assert control('status')['generation'] == before['generation']
            assert text(210) == '12.5', 'refusing one group must preserve unrelated drafts'
        click(131)
        assert text(210) == '12.5', 'resetting this page must preserve another page draft'
        click(501)
        for button, mode in [(117, 'global'), (118, 'direct'), (116, 'rule')]:
            click(button)
            wait(lambda: control('status')['outbound_mode'] == mode, 'outbound mode confirmation')
            wait(lambda: text(302) == '后台核心已确认', 'mode acknowledgement')
            assert text(210) == '12.5', 'confirmed mode changes must preserve the upload draft'
        click(505)
        click(113)  # Our own confirmed mode edits can advance this unrelated draft.
        wait(lambda: text(302) == '后台核心已确认', 'draft follows our confirmed changes')
        assert control('status')['upload_bytes_per_second'] == 1562500
        assert text(210) == '12.500000'
        edit(210, '13.5')
        control('family', 'ipv4-only')  # An external writer must still conflict.
        current = control('status')
        click(113)
        wait(lambda: '配置已被其他界面修改' in text(302), 'stale draft must retain its original generation')
        assert control('status')['generation'] == current['generation']
        assert text(210) == '13.5', 'conflict must preserve the unsaved value'
        click(131)
        wait(lambda: text(210) == f'{current["upload_bytes_per_second"] / 125000:.6f}',
             'explicit reset must restore confirmed values')
        edit(210, '12.5')
        click(113)
        wait(lambda: text(302) == '后台核心已确认', 'fresh draft acknowledgement')
        assert control('status')['upload_bytes_per_second'] == 1562500
        assert text(210) == '12.500000'
        click(106)
        assert proc.wait(timeout=5) == 0
        return visual
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait(timeout=5)
