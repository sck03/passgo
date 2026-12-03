"""Read-only resource counters for explicitly owned acceptance processes."""
import os
from pathlib import Path


def sample(pid):
    if os.name == 'nt':
        import ctypes as c
        from ctypes import wintypes as w
        class Memory(c.Structure):
            _fields_ = [('cb', w.DWORD), ('faults', w.DWORD)] + [(name, c.c_size_t) for name in
                ('peak_rss', 'rss', 'peak_paged', 'paged', 'peak_nonpaged', 'nonpaged', 'private', 'peak_private')]
        kernel = c.WinDLL('kernel32', use_last_error=True)
        psapi = c.WinDLL('psapi', use_last_error=True)
        kernel.OpenProcess.argtypes = [w.DWORD, w.BOOL, w.DWORD]
        kernel.OpenProcess.restype = w.HANDLE
        kernel.CloseHandle.argtypes = [w.HANDLE]
        kernel.GetProcessTimes.argtypes = [w.HANDLE] + [c.POINTER(w.FILETIME)] * 4
        kernel.GetProcessHandleCount.argtypes = [w.HANDLE, c.POINTER(w.DWORD)]
        psapi.GetProcessMemoryInfo.argtypes = [w.HANDLE, c.POINTER(Memory), w.DWORD]
        handle = kernel.OpenProcess(0x0400 | 0x0010, False, pid)
        if not handle:
            return None
        try:
            memory = Memory(); memory.cb = c.sizeof(memory)
            created, exited, system, user = (w.FILETIME() for _ in range(4))
            handles = w.DWORD()
            if not psapi.GetProcessMemoryInfo(handle, c.byref(memory), memory.cb):
                return None
            if not kernel.GetProcessTimes(handle, c.byref(created), c.byref(exited), c.byref(system), c.byref(user)):
                return None
            kernel.GetProcessHandleCount(handle, c.byref(handles))
            cpu = sum((value.dwHighDateTime << 32) | value.dwLowDateTime for value in (system, user)) / 10_000_000
            return {'pid': pid, 'rss_bytes': memory.rss, 'peak_rss_bytes': memory.peak_rss,
                    'private_bytes': memory.private, 'cpu_seconds': cpu, 'handles': handles.value}
        finally:
            kernel.CloseHandle(handle)
    if Path('/proc').exists():
        try:
            root = Path('/proc') / str(pid)
            values = dict(line.split(':', 1) for line in (root / 'status').read_text().splitlines() if ':' in line)
            stat = (root / 'stat').read_text().rsplit(')', 1)[1].split()
            return {'pid': pid, 'rss_bytes': int(values.get('VmRSS', '0 kB').split()[0]) * 1024,
                    'peak_rss_bytes': int(values.get('VmHWM', '0 kB').split()[0]) * 1024,
                    'threads': int(values['Threads']), 'handles': len(list((root / 'fd').iterdir())),
                    'cpu_seconds': (int(stat[11]) + int(stat[12])) / os.sysconf('SC_CLK_TCK')}
        except (OSError, KeyError, ValueError):
            return None
    return None
