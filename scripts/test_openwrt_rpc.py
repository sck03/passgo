"""Verify real RPC lock admission without privileged router operations."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]


@unittest.skipUnless(os.name != 'nt' and shutil.which('flock'), 'requires POSIX flock')
class RpcAdmission(unittest.TestCase):
    def test_slow_measurement_does_not_block_confirmation_or_stop(self):
        base = ROOT / '.local/tests'
        base.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='rpc-lock-', dir=base) as directory:
            local = Path(directory)
            script = (ROOT / 'platforms/openwrt/passgo.rpc').read_text()
            script = script.replace('. /usr/share/libubox/jshn.sh', ':')
            script = script.replace('/var/run', str(local))
            script = script.replace('/usr/libexec/passgo-supervisor', 'supervisor')
            script = script.replace('/etc/init.d/passgo', 'service')
            mocks = '''
json_load() { :; }
json_get_var() {
    case "$2" in
    instance) value=00000000000000000000000000000000 ;;
    generation) value=1 ;; node) value=fixture ;; protocol) value=anchor ;;
    esac
    printf -v "$1" '%s' "$value"
}
reply() { echo "${2:-OK}"; }
uci() { :; }
service() { :; }
supervisor() { :; }
CORE="$TEST_ROOT/core"
'''
            script = script.replace('case "${1:-}" in', mocks + '\ncase "${1:-}" in', 1)
            rpc = local / 'rpc'
            rpc.write_text(script)
            core = local / 'core'
            core.write_text('#!/bin/sh\ntouch "$TEST_ROOT/started"\nwhile [ ! -e "$TEST_ROOT/release" ]; do sleep 0.05; done\necho measured\n')
            core.chmod(0o700)
            env = dict(os.environ, TEST_ROOT=str(local))
            def request(method):
                return subprocess.run(['bash', str(rpc), 'call', method], input='{}',
                                      text=True, capture_output=True, env=env, timeout=3)
            probe = subprocess.Popen(['bash', str(rpc), 'call', 'test_node'], stdin=subprocess.PIPE,
                                     stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env)
            try:
                probe.stdin.write('{}'); probe.stdin.close(); probe.stdin = None
                deadline = time.monotonic() + 3
                while not (local / 'started').exists():
                    self.assertIsNone(probe.poll())
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.02)
                self.assertEqual(request('test_node').stdout.strip(), 'BUSY')
                for method in ['confirm', 'stop']:
                    result = request(method)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertNotIn('BUSY', result.stdout)
                self.assertIsNone(probe.poll(), 'measurement should still be in progress')
            finally:
                (local / 'release').touch()
                probe.communicate(timeout=3)
            self.assertEqual(probe.returncode, 0)


if __name__ == '__main__':
    unittest.main()
