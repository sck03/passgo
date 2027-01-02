"""Real local Unix peers exercise the C observer; no routing or host changes."""
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import tempfile
import threading
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
CONTROL_VERSION = 4
if os.name != 'nt' and not shutil.which('cc'):
    raise RuntimeError('A POSIX C compiler is required; observer tests were not executed.')

@unittest.skipUnless(os.name != 'nt' and shutil.which('cc'), 'requires a POSIX C compiler and Unix sockets')
class Observer(unittest.TestCase):
    def setUp(self):
        parent = ROOT / '.local/tests'
        parent.mkdir(parents=True, exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(prefix='observe-', dir=parent)
        self.root = Path(self.temp.name)
        self.state = self.root / 'state'
        self.proc = self.root / 'proc'
        self.state.mkdir(); self.proc.mkdir()
        self.pid = os.getpid()
        self.birth = 1234
        self.process = self.proc / str(self.pid)
        self.process.mkdir()
        (self.process / 'exe').symlink_to('/usr/bin/passgo')
        self.write_stat(self.birth)
        (self.process / 'status').write_text('VmRSS:\t20 kB\n')
        (self.process / 'smaps_rollup').write_text('Pss:\t18 kB\nAnonymous:\t8 kB\n')
        (self.proc / 'stat').write_text('cpu 10 0 5 100 0 0 0 0\ncpu0 10 0 5 100 0 0 0 0\n')
        (self.proc / 'sys/kernel/random').mkdir(parents=True)
        (self.proc / 'sys/kernel/random/boot_id').write_text('boot\n')
        (self.proc / 'uptime').write_text('1000.50 100.0\n')
        (self.state / 'child').write_text(f'{self.pid} {self.birth}\n')
        (self.state / 'phase').write_text('active\n')
        (self.state / 'activation').write_text('a' * 32 + '\n')
        (self.state / 'confirmed').touch()
        (self.root / 'config').touch(); (self.root / 'credentials').touch()
        self.endpoint = self.root / 'control.sock'
        self.binary = self.root / 'observe'
        definitions = {'PG_STATE': self.state, 'PG_PROC': self.proc, 'PG_CONTROL': self.endpoint,
                       'PG_PROFILE_DIR': self.root, 'PG_CONFIG': self.root / 'config', 'PG_CREDENTIALS': self.root / 'credentials'}
        flags = [f'-D{key}="{value}"' for key, value in definitions.items()]
        instrumentation = ['-fsanitize=address,undefined', '-fno-omit-frame-pointer'] if os.environ.get('PASSGO_OBSERVER_SANITIZE') == '1' else []
        subprocess.run(['cc', '-std=c11', '-Os', '-Wall', '-Wextra', '-Werror', *instrumentation, *flags,
                        str(ROOT / 'platforms/openwrt/observe.c'), '-o', str(self.binary)], check=True, capture_output=True)
    def tearDown(self):
        self.temp.cleanup()
    def write_stat(self, birth):
        fields = ['0'] * 22
        fields[0] = 'S'; fields[11] = '4'; fields[12] = '2'; fields[19] = str(birth)
        (self.process / 'stat').write_text(f'{self.pid} (name with ) spaces) ' + ' '.join(fields))
    def response(self):
        return {'version': CONTROL_VERSION, 'error': None, 'snapshot': None, 'probe': None,
                'health': {'instance': 'b' * 32, 'generation': 1, 'network_generation': 1,
                           'sequence': 1,
                           'running': True, 'active_flows': 0, 'application_upload_bytes': 0,
                           'application_download_bytes': 0, 'application_upload_rate': 12, 'application_download_rate': 0}}
    def run_peer(self, body=None, framed=True, mutate=None, chunked=False):
        if self.endpoint.exists(): self.endpoint.unlink()
        listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        listener.bind(str(self.endpoint)); listener.listen(1)
        errors = []
        body = json.dumps(self.response()).encode() if body is None else body
        def peer():
            try:
                conn, _ = listener.accept()
                with conn:
                    request = b''
                    while not request.endswith(b'\n'): request += conn.recv(4096)
                    self.assertEqual(json.loads(request), {'version': CONTROL_VERSION, 'command': {'type': 'health'}})
                    if mutate: mutate()
                    payload = body + (b'\n' if framed else b'')
                    for offset in range(0, len(payload), 3 if chunked else len(payload)):
                        try: conn.sendall(payload[offset:offset + (3 if chunked else len(payload))])
                        except (BrokenPipeError, ConnectionResetError): break
            except BaseException as error: errors.append(error)
            finally: listener.close()
        task = threading.Thread(target=peer)
        task.start()
        result = subprocess.run([str(self.binary)], text=True, encoding='utf-8', capture_output=True, timeout=6)
        task.join(timeout=2); self.assertFalse(task.is_alive())
        if errors: raise errors[0]
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout)
    def test_uninitialized_requires_absence_of_all_runtime_state(self):
        def phase():
            return json.loads(subprocess.check_output([self.binary]))['gateway']['phase']
        for name in ('child', 'phase', 'activation', 'confirmed'):
            (self.state / name).unlink()
        self.assertEqual(phase(), 'uninitialized')
        fence = self.state / 'preparing'
        fence.touch()
        self.assertEqual(phase(), 'preparing')
        fence.write_text('ingress\n')
        (self.state / 'phase').write_text('blocked\n')
        waiting = json.loads(subprocess.check_output([self.binary]))['gateway']
        self.assertEqual(waiting['phase'], 'preparing')
        self.assertTrue(waiting['interface_waiting'] and waiting['failure_blocked'])
        fence.write_text('')
        (self.state / 'phase').write_text('stopped\n')
        self.assertEqual(phase(), 'preparing')
        (self.root / 'activation.pending').touch()
        fence.unlink()
        self.assertEqual(phase(), 'recovering')
        (self.root / 'activation.pending').unlink()
        (self.state / 'phase').unlink()
        self.assertEqual(phase(), 'uninitialized')
        for marker in (self.state / 'owner', self.state / 'child', self.state / 'phase',
                       self.endpoint, self.root / 'activation.pending', self.root / 'restore.pending'):
            marker.touch()
            self.assertNotEqual(phase(), 'uninitialized')
            marker.unlink()

    def test_actual_peer_short_reads_and_process_counters(self):
        result = self.run_peer(chunked=True)
        self.assertTrue(result['core']['running'])
        self.assertEqual(result['process']['rss_bytes'], 20 * 1024)
        self.assertEqual(result['process']['pss_bytes'], 18 * 1024)
        self.assertEqual(result['process']['cpu_ticks'], 6)
        self.assertEqual(result['gateway']['confirmation'], 'confirmed')
    def test_old_and_unknown_versions_are_not_success(self):
        for version in (1, CONTROL_VERSION - 1, CONTROL_VERSION + 1, str(CONTROL_VERSION), None):
            with self.subTest(version=version):
                wrong = self.response(); wrong['version'] = version
                value = self.run_peer(json.dumps(wrong).encode())
                self.assertIsNone(value['core']); self.assertIsNone(value['process'])
    def test_truncated_frame_and_large_message_are_not_success(self):
        for body, framed in [(json.dumps({'version': CONTROL_VERSION}).encode(), True),
                             (json.dumps(self.response()).encode(), False), (b'x' * 65537, True)]:
            value = self.run_peer(body, framed)
            self.assertIsNone(value['core']); self.assertIsNone(value['process'])
    def test_reused_pid_and_activation_changes_discard_old_observations(self):
        value = self.run_peer(mutate=lambda: self.write_stat(self.birth + 1))
        self.assertIsNone(value['core']); self.assertIsNone(value['process'])
        self.write_stat(self.birth)
        value = self.run_peer(mutate=lambda: (self.state / 'activation').write_text('c' * 32))
        self.assertIsNone(value['core']); self.assertIsNone(value['gateway']['activation'])
    def test_pending_deadline_uses_boot_and_monotonic_time(self):
        (self.state / 'confirmed').unlink()
        for deadline, expected in [('boot 1030', 'pending'), ('other 1030', 'pending_unknown'), ('boot 999', 'expired')]:
            (self.state / 'deadline').write_text(deadline)
            value = self.run_peer()
            self.assertEqual(value['gateway']['confirmation'], expected)
        self.assertEqual(value['gateway']['pending'], 0)

if __name__ == '__main__': unittest.main()
