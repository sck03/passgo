"""Verify real RPC lock admission without privileged router operations."""
import os
import hashlib
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]


class GatewayReceipt(unittest.TestCase):
    def test_display_reads_do_not_contend_with_mutations(self):
        bash = shutil.which('bash') or str(Path(shutil.which('git')).parent.parent / 'bin/bash.exe')
        script = (ROOT / 'platforms/openwrt/passgo.rpc').read_text(encoding='utf-8')
        script = script.replace('. /usr/share/libubox/jshn.sh', ':')
        mocks = r'''
load_input() { :; }; json_load() { :; }; json_select() { :; }
json_get_var() { case "$2" in text) printf -v "$1" '{}';; output) printf -v "$1" '';; type) printf -v "$1" '%s' "$READ_ACTION";; esac; }
flock() { return 1; }
reply() { echo "${2:-OK}"; }
core() { echo "$*"; }
CORE=core
'''
        base = ROOT / '.local/tests'
        base.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='rpc-display-', dir=base) as tmp:
            local = Path(tmp).as_posix()
            if os.name == 'nt': local = '/' + local[0].lower() + local[2:]
            script = script.replace('/var/run', local)
            script = script.replace('case "${1:-}" in', mocks + '\ncase "${1:-}" in', 1)
            for action in ['inspect', 'inspect_page', 'export_chunk', 'rules', 'rule', 'verify', 'save']:
                result = subprocess.run([bash, '--noprofile', '--norc', '-s', '--', 'call', 'profile_editor'],
                    input=script, text=True, encoding='utf-8', capture_output=True, timeout=10,
                    env=dict(os.environ, READ_ACTION=action))
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.strip(), 'BUSY' if action in ['verify','save'] else 'openwrt profile')

    def test_read_only_preview_and_receipt_bound_to_candidate_not_later_writer(self):
        base = ROOT / '.local/tests'
        base.mkdir(parents=True, exist_ok=True)
        bash = shutil.which('bash') or str(Path(shutil.which('git')).parent.parent / 'bin/bash.exe')
        with tempfile.TemporaryDirectory(prefix='rpc-receipt-', dir=base) as tmp:
            directory = Path(tmp)
            local = directory.as_posix()
            if os.name == 'nt':
                local = '/' + local[0].lower() + local[2:]
            live = directory / 'passgo'
            live.write_bytes(b'original')
            script = (ROOT / 'platforms/openwrt/passgo.rpc').read_text(encoding='utf-8')
            script = script.replace('. /usr/share/libubox/jshn.sh', ':')
            for old, new in [('/etc/config/passgo', local + '/passgo'), ('/etc/passgo', local + '/etc-passgo'),
                             ('/var/run', local), ('/usr/libexec/passgo-supervisor', 'supervisor'),
                             ('/etc/init.d/passgo restart', 'restart')]:
                script = script.replace(old, new)
            mocks = r'''
flock() { [[ "$*" != '-n 7' || -z "$BUSY_COMMIT" ]]; }
load_input() { :; }
json_get_var() { case "$2" in revision) printf -v "$1" %s "$BASE";; apply) printf -v "$1" true;; *) printf -v "$1" fixture;; esac; }
json_init() { :; }; json_dump() { :; }; json_load() { :; }; json_select() { :; }; json_get_keys() { keys=''; }
json_add_string() { printf '%s=%s\n' "$1" "$2"; }; json_add_boolean() { json_add_string "$@"; }
supervisor() { if [ "$1" = preview ]; then printf planned; fi; }
uci() { if [[ "$*" == *'commit passgo' ]]; then printf candidate > "$2/passgo"; fi; }
restart() { printf later > "$LIVE"; return 1; }
'''
            script = script.replace('case "${1:-}" in', mocks + '\ncase "${1:-}" in', 1)
            def request(method, content, busy=False):
                result = subprocess.run([bash, '--noprofile', '--norc', '-s', '--', 'call', method],
                    input=script, text=True, encoding='utf-8', capture_output=True, timeout=10,
                    env=dict(os.environ, BASE=hashlib.sha256(content).hexdigest(), LIVE=local + '/passgo',
                             BUSY_COMMIT='1' if busy else ''))
                self.assertEqual(result.returncode, 0, result.stderr)
                return dict(line.split('=', 1) for line in result.stdout.splitlines())
            self.assertEqual(request('preview_gateway', b'original')['preview'], 'planned')
            self.assertEqual(request('save_gateway', b'original', busy=True)['code'], 'BUSY')
            intent = directory / 'etc-passgo' / 'restore.pending'
            intent.parent.mkdir()
            intent.touch()
            self.assertEqual(request('save_gateway', b'original')['code'], 'BUSY')
            intent.unlink()
            self.assertEqual(live.read_bytes(), b'original')
            saved = request('save_gateway', b'original')
            self.assertEqual(saved['code'], 'SAVED_RESTART_FAILED')
            self.assertEqual(saved['revision'], hashlib.sha256(b'candidate').hexdigest())
            self.assertEqual(live.read_bytes(), b'later')
            self.assertEqual(request('save_gateway', b'candidate')['code'], 'GATEWAY_CONFLICT')


@unittest.skipUnless(os.name != 'nt' and shutil.which('flock'), 'requires POSIX flock')
class RpcAdmission(unittest.TestCase):
    def test_slow_measurement_does_not_block_confirmation_or_stop(self):
        base = ROOT / '.local/tests'
        base.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='rpc-lock-', dir=base) as directory:
            local = Path(directory)
            script = (ROOT / 'platforms/openwrt/passgo.rpc').read_text(encoding='utf-8')
            script = script.replace('. /usr/share/libubox/jshn.sh', ':')
            script = script.replace('/var/run', str(local))
            script = script.replace('/usr/libexec/passgo-supervisor', 'supervisor')
            script = script.replace('/etc/init.d/passgo', 'service')
            mocks = '''
json_load() { :; }
json_get_var() {
    case "$2" in
    instance|activation) value=00000000000000000000000000000000 ;;
    generation) value=1 ;; node) value=fixture ;; protocol) value=anchor ;;
    esac
    printf -v "$1" '%s' "$value"
}
reply() { echo "${2:-OK}"; }
uci() { :; }
service() { :; }
supervisor() { [ "$1" = confirm ] && [ "$2" = 00000000000000000000000000000000 ]; }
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
                    if method == 'confirm': self.assertEqual(result.stdout.strip(), 'OK')
                self.assertIsNone(probe.poll(), 'measurement should still be in progress')
            finally:
                (local / 'release').touch()
                probe.communicate(timeout=3)
            self.assertEqual(probe.returncode, 0)


if __name__ == '__main__':
    unittest.main()
