"""Verify real RPC lock admission without privileged router operations."""
import os
import hashlib
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import unittest
from protocol_catalog import PROTOCOLS

ROOT = Path(__file__).resolve().parents[1]
# Windows runners may expose only Git's cmd directory on PATH.
BASH = shutil.which('bash') or str(Path(shutil.which('git')).parent.parent / 'bin/bash.exe')


class GatewayReceipt(unittest.TestCase):
    def test_preflight_reports_actionable_gateway_errors_without_raw_details(self):
        script = (ROOT / 'platforms/openwrt/passgo.rpc').read_text(encoding='utf-8')
        script = script.replace('. /usr/share/libubox/jshn.sh', ':')
        script = script.replace('/usr/libexec/passgo-supervisor', 'supervisor')
        mocks = r'''
json_load() { :; }; json_get_var() { printf -v "$1" 1; }
json_add_boolean() { printf '%s=%s\n' "$1" "$2"; }
json_add_string() { printf '%s=%s\n' "$1" "$2"; }; json_dump() { :; }
core() { printf '{"ok":true,"ready":true,"code":"READY"}'; }
supervisor() { [ "$1" = validate ] || exit 97; printf '%s\n' "$TEST_DETAIL" >&2; return 1; }
CORE=core
'''
        script = script.replace('case "${1:-}" in', mocks + '\ncase "${1:-}" in', 1)
        cases = [
            ('selected-client mode requires at least one IP/CIDR or MAC', 'GATEWAY_CLIENTS_REQUIRED', '设备控制'),
            ('invalid LAN selector', 'INTERFACE_NOT_FOUND', 'LAN 接口'),
            ('LAN selection ambiguous', 'INTERFACE_NOT_FOUND', '手动选择'),
            ('managed capture requires IPv6 configuration', 'TUN_IPV6_REQUIRED', '入站与 TUN'),
            ('managed capture requires DNS interception and usable dual-stack peers', 'GATEWAY_DNS_REQUIRED', 'DNS 设置'),
            ('unsupported Fake-IP journal format', 'FAKE_IP_STORE_INVALID', '持久化文件'),
            ('FAKE_IP_STORE_BUSY', 'FAKE_IP_STORE_BUSY', '持有它的核心'),
            ('Fake-IP range changed; stop the core and clear the saved cache', 'FAKE_IP_STORE_INVALID', 'DNS 设置'),
            ('Missing dependency: nft', 'MISSING_DEPENDENCY', '运行组件'),
            ('Missing dependency: private-component-fixture', 'MISSING_DEPENDENCY', '运行组件'),
            ('fw4 forward chain required', 'FW4_NOT_READY', 'fw4'),
            ('LAN interface unavailable', 'INTERFACE_NOT_FOUND', 'LAN 接口'),
            ('OpenWrt 25.12 or newer required', 'UNSUPPORTED_OPENWRT', '25.12'),
            ('unknown validation error', 'GATEWAY_CONFIGURATION_INVALID', '网关配置检查失败'),
        ]
        base = ROOT / '.local/tests'
        base.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='rpc-preflight-', dir=base) as directory:
            local = Path(directory).as_posix()
            if os.name == 'nt': local = '/' + local[0].lower() + local[2:]
            script = script.replace('/var/run', local)
            for detail, code, hint in cases:
                with self.subTest(code=code, detail=detail):
                    result = subprocess.run([BASH, '--noprofile', '--norc', '-s', '--', 'call', 'preflight'],
                        input=script, text=True, encoding='utf-8', capture_output=True, timeout=5,
                        env=dict(os.environ, TEST_DETAIL=detail + '\nprivate-token-fixture'))
                    self.assertEqual(result.returncode, 0, result.stderr)
                    report = dict(line.split('=', 1) for line in result.stdout.splitlines())
                    self.assertEqual(report['ok'], '0')
                    self.assertEqual(report['ready'], '0')
                    self.assertEqual(report['code'], code)
                    self.assertIn(hint, report['message'])
                    if detail == 'Missing dependency: nft':
                        self.assertEqual(report['component'], 'nft')
                        self.assertIn('nft', report['message'])
                    else:
                        self.assertNotIn('component', report)
                    self.assertNotIn('private-component-fixture', result.stdout + result.stderr)
                    self.assertNotIn('private-token-fixture', result.stdout + result.stderr)

    def test_owned_log_cron_is_idempotent_and_preserves_foreign_jobs(self):
        source = (ROOT / 'platforms/openwrt/passgo-log-cron').read_text(encoding='utf-8')
        base = ROOT / '.local/tests'
        base.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='log-cron-', dir=base) as directory:
            local = Path(directory).as_posix()
            if os.name == 'nt': local = '/' + local[0].lower() + local[2:]
            source = source.replace('/etc/crontabs', local+'/crontabs').replace('/var/lock', local+'/locks')
            source = source.replace('/var/run/passgo-owned', local+'/state')
            if os.name == 'nt': source = source.replace('flock -w 5 9', ': # flock is exercised on Linux')
            root = Path(directory)/'crontabs/root'
            root.parent.mkdir()
            state = Path(directory)/'state'
            state.mkdir()
            marker = state/'log-maintenance-enabled'
            def run(action):
                return subprocess.run([BASH,'--noprofile','--norc','-s','--',action], input=source,
                    text=True, encoding='utf-8', capture_output=True, timeout=5)
            foreign = '5 * * * * /usr/bin/other-service\n'
            legacy = '* * * * * /usr/bin/passgo logs --role client prune >/dev/null 2>&1 # PassGo logs v1\n'
            recent = '* * * * * /usr/libexec/passgo-log-cron run >/dev/null 2>&1 # PassGo logs v1\n'
            self.assertEqual(run('remove').returncode, 0)
            self.assertFalse(root.exists())
            self.assertNotEqual(run('install').returncode, 0)
            for action in ('remove', 'run'):
                marker.touch()
                root.write_bytes((legacy+foreign+recent+recent).encode())
                result = run(action)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, '')
                self.assertFalse(marker.exists())
                self.assertEqual(root.read_bytes(), foreign.encode())
                modified = root.stat().st_mtime_ns
                self.assertEqual(run(action).returncode, 0)
                self.assertEqual(modified, root.stat().st_mtime_ns)
            conflict = foreign+'* * * * * /usr/bin/other-command # PassGo logs v1\n'
            root.write_bytes((recent+conflict).encode())
            self.assertNotEqual(run('remove').returncode, 0)
            self.assertEqual(root.read_bytes(), (recent+conflict).encode())

    def test_profile_download_returns_a_job_and_polling_never_stops_the_core(self):
        script = (ROOT / 'platforms/openwrt/passgo.rpc').read_text(encoding='utf-8').replace('. /usr/share/libubox/jshn.sh', ':')
        base = ROOT / '.local/tests'
        base.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='rpc-download-', dir=base) as tmp:
            local = Path(tmp).as_posix()
            if os.name == 'nt': local = '/' + local[0].lower() + local[2:]
            uuid = Path(tmp) / 'uuid'
            uuid.write_bytes(b'12345678-1234-1234-1234-123456789abc\n')
            script = script.replace('/var/run', local).replace('/proc/sys/kernel/random/uuid', local + '/uuid')
            mocks = r'''
load_input() { :; }
json_get_var() { case "$2" in url) printf -v "$1" https://source.invalid/profile;; job) printf -v "$1" %s "$REQUEST_JOB";; esac; }
json_init() { :; }; json_add_boolean() { :; }; json_add_string() { :; }
json_dump() { printf '{"ok":true,"running":true,"job":"%s"}' "$job"; }
reply() { printf '%s' "$2"; }
flock() { return 0; }
control() { echo forbidden >&2; exit 97; }
core() {
    source=$(cat); [ "$source" = https://source.invalid/profile ] || return 1
    : > "$TEST_STARTED"
    while [ ! -f "$TEST_RELEASE" ]; do sleep .01; done
    printf '{"version":1}'
}
CORE=core
'''
            script = script.replace('case "${1:-}" in', mocks + '\ncase "${1:-}" in', 1)
            release = Path(tmp) / 'release'
            started = Path(tmp) / 'started'
            result_file = Path(tmp) / 'passgo-profile-download/result.json'
            def request(method, job=''):
                return subprocess.run([BASH, '--noprofile', '--norc', '-s', '--', 'call', method], input=script,
                    text=True, encoding='utf-8', capture_output=True, timeout=5,
                    env=dict(os.environ, REQUEST_JOB=job, TEST_STARTED=local+'/started', TEST_RELEASE=local+'/release'))
            try:
                response = request('fetch_profile')
                self.assertEqual(response.returncode, 0, response.stderr)
                job = __import__('json').loads(response.stdout)['job']
                deadline = time.monotonic() + 5
                while not started.exists() and time.monotonic() < deadline:
                    time.sleep(.01)
                self.assertTrue(started.exists(), 'the background download must start')
                self.assertFalse(result_file.exists(), 'RPC must return while download is blocked')
                self.assertEqual(request('fetch_profile_status', 'invalid').stdout, 'PROFILE_DOWNLOAD_INVALID')
                self.assertEqual(request('fetch_profile_status', '0' * 32).stdout, 'PROFILE_DOWNLOAD_CHANGED')
                result = request('fetch_profile_status', job)
                self.assertTrue(__import__('json').loads(result.stdout)['running'])
                self.assertFalse(result_file.exists(), 'status must return without finishing download')
                release.touch()
                for _ in range(20):
                    result = request('fetch_profile_status', job)
                    if result.stdout == '{"version":1}': break
                    time.sleep(.1)
                self.assertEqual(result.stdout, '{"version":1}', result.stderr)
            finally:
                # Release the owned worker even if an assertion fails, before deleting its files.
                release.touch()
                deadline = time.monotonic() + 5
                while (Path(tmp)/'passgo-profile-download/job').exists() and not result_file.exists() and time.monotonic() < deadline:
                    time.sleep(.01)

    def test_logs_read_only_the_owned_store_without_system_log_fallback(self):
        script = (ROOT / 'platforms/openwrt/passgo.rpc').read_text(encoding='utf-8')
        script = script.replace('. /usr/share/libubox/jshn.sh', ':')
        mocks = r'''
reply() { printf '%s' "$2"; }
logread() { echo forbidden >&2; return 97; }
load_input() { :; }
json_get_var() {
    case "$2" in
        scope) printf -v "$1" '%s' "$LOG_SCOPE" ;;
        before) printf -v "$1" '%s' "$LOG_BEFORE" ;;
        current) printf -v "$1" '%s' "$LOG_CURRENT" ;;
        start_confirmed) printf -v "$1" '%s' "$CONFIRMED" ;;
        *) return 1 ;;
    esac
}
log_identity() { printf '99:123'; }
core() { [ "$*" = "$EXPECTED_ARGS" ] || return 98; [ "$CORE_FAIL" = 0 ] || return 1; cat "$LOG_FIXTURE"; }
json_load() { json_value=$1; }
json_init() { json_value='{}'; }
json_add_string() { json_value=$(printf '%s' "$json_value" | python -c 'import json,sys; v=json.load(sys.stdin); v[sys.argv[1]]=sys.argv[2]; print(json.dumps(v))' "$1" "$2"); }
json_add_boolean() { json_value=$(printf '%s' "$json_value" | python -c 'import json,sys; v=json.load(sys.stdin); v[sys.argv[1]]=sys.argv[2]=="1"; print(json.dumps(v))' "$1" "$2"); }
json_dump() { printf '%s' "$json_value"; }
CORE=core
'''
        script = script.replace('case "${1:-}" in', mocks + '\ncase "${1:-}" in', 1)
        base = ROOT / '.local/tests'
        base.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='rpc-logs-', dir=base) as directory:
            fixture = Path(directory) / 'syslog.txt'
            fixture.write_text(__import__('json').dumps({'ok':True, 'text':'passgo-core: OPEN_DIAL', 'retention_hours':24, 'capacity_bytes':4194304}), encoding='utf-8')
            local = fixture.as_posix()
            if os.name == 'nt': local = '/' + local[0].lower() + local[2:]
            script = script.replace('/var/run', local.rsplit('/', 1)[0])
            (Path(directory) / 'passgo-management.log').write_text('CORE_EXITED stage=core-ready', encoding='utf-8')
            (Path(directory) / 'passgo-startup.json').write_text('{"ready":false,"code":"INTERFACE_NOT_FOUND"}', encoding='utf-8')
            for scope, failed, before, current, confirmed, error in (
                    ('', '0', '', '', '', ''), ('warning', '0', '', '', '', ''),
                    ('read', '1', '', '', '', ''), ('other', '0', '', '', '', 'INVALID_LOG_SCOPE'),
                    ('error', '0', 'a'*72, '', '', ''), ('read', '0', '../'*24, '', '', 'INVALID_LOG_CURSOR'),
                    ('read', '1', 'c'*72, '', '', 'LOG_PAGE_UNAVAILABLE'),
                    ('info', '0', '', '1', '1', ''), ('error', '0', '', '1', '0', 'LOG_INSTANCE_UNAVAILABLE')):
                args = 'logs --role client read --level ' + (scope if scope not in ('', 'read') else 'all')
                if before: args += ' --before ' + before
                if current: args += ' --pid 99'
                result = subprocess.run([BASH, '--noprofile', '--norc', '-s', '--', 'call', 'logs'],
                    input=script, text=True, encoding='utf-8', capture_output=True, timeout=10,
                    env=dict(os.environ, LOG_FIXTURE=local, CORE_FAIL=failed, LOG_SCOPE=scope, LOG_BEFORE=before,
                             LOG_CURRENT=current, CONFIRMED=confirmed, EXPECTED_ARGS=args))
                self.assertEqual(result.returncode, 0, result.stderr)
                if error:
                    self.assertEqual(result.stdout, error)
                    continue
                report = __import__('json').loads(result.stdout)
                self.assertTrue(report['ok'])
                self.assertEqual(report['core_log_available'], failed == '0')
                if before or current:
                    self.assertNotIn('management_text', report)
                    self.assertNotIn('startup_report', report)
                else:
                    self.assertIn('CORE_EXITED', report['management_text'])
                    self.assertIn('INTERFACE_NOT_FOUND', report['startup_report'])
                if failed == '0':
                    self.assertEqual(report['text'], 'passgo-core: OPEN_DIAL')
                    self.assertEqual(report['retention_hours'], 24)
                self.assertNotIn('forbidden', result.stderr)

    def test_display_reads_do_not_contend_with_mutations(self):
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
            for action in ['inspect', 'inspect_page', 'export_chunk', 'rules', 'rule', 'verify', 'preview', 'history', 'save']:
                result = subprocess.run([BASH, '--noprofile', '--norc', '-s', '--', 'call', 'profile_editor'],
                    input=script, text=True, encoding='utf-8', capture_output=True, timeout=10,
                    env=dict(os.environ, READ_ACTION=action))
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.strip(), 'BUSY' if action == 'save' else 'openwrt profile')

    def test_read_only_preview_and_receipt_bound_to_candidate_not_later_writer(self):
        base = ROOT / '.local/tests'
        base.mkdir(parents=True, exist_ok=True)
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
json_get_var() { case "$2" in output) printf -v "$1" %s "";; type) printf -v "$1" %s save;; revision) printf -v "$1" %s "$BASE";; apply) printf -v "$1" %s "$APPLY";; candidate) printf -v "$1" %s "$PLAN";; *) printf -v "$1" fixture;; esac; }
json_init() { :; }; json_dump() { :; }; json_load() { :; }; json_select() { :; }; json_get_keys() { keys=''; }
json_get_type() {
    case "$2" in
        scope|dns|ipv6|failure) kind=string ;;
        interfaces) kind="$SCHEMA" ;;
        *) kind=array ;;
    esac
}
json_add_string() { printf '%s=%s\n' "$1" "$2"; }; json_add_boolean() { json_add_string "$@"; }
supervisor() { case "$1" in preview|review) printf %s "$MAPPING";; *) return 1;; esac; }
uci() { if [[ "$*" == *'commit passgo' ]]; then printf candidate > "$2/passgo"; fi; }
restart() { printf later > "$LIVE"; return 1; }
'''
            script = script.replace('case "${1:-}" in', mocks + '\ncase "${1:-}" in', 1)
            def request(method, content, busy=False, mapping='planned', apply=True, schema='array'):
                revision = hashlib.sha256(content).hexdigest()
                candidate = hashlib.sha256((revision+'\nfixture\nplanned').encode()).hexdigest()
                result = subprocess.run([BASH, '--noprofile', '--norc', '-s', '--', 'call', method],
                    input=script, text=True, encoding='utf-8', capture_output=True, timeout=10,
                    env=dict(os.environ, BASE=revision, PLAN=candidate, MAPPING=mapping, APPLY=str(apply).lower(), LIVE=local + '/passgo',
                             SCHEMA=schema, BUSY_COMMIT='1' if busy else ''))
                self.assertEqual(result.returncode, 0, result.stderr)
                return dict(line.split('=', 1) for line in result.stdout.splitlines())
            preview = request('preview_gateway', b'original')
            self.assertEqual(preview['preview'], 'planned')
            self.assertEqual(preview['candidate'], hashlib.sha256(
                (preview['revision']+'\nfixture\nplanned').encode()).hexdigest())
            for apply in [False, True]:
                self.assertEqual(request('save_gateway', b'original', mapping='moved', apply=apply)['code'], 'GATEWAY_PLAN_CHANGED')
                self.assertEqual(live.read_bytes(), b'original')
            for method in ['preview_gateway', 'save_gateway']:
                for schema in ['string','object','']:
                    self.assertEqual(request(method,b'original',schema=schema)['code'], 'GATEWAY_CONFIGURATION_INVALID')
                    self.assertEqual(live.read_bytes(), b'original')
            self.assertEqual(request('save_gateway', b'original', busy=True)['code'], 'BUSY')
            intent = directory / 'etc-passgo' / 'restore.pending'
            intent.parent.mkdir()
            intent.touch()
            self.assertEqual(request('save_gateway', b'original')['code'], 'BUSY')
            intent.unlink()
            activation = intent.with_name('activation.pending')
            activation.touch()
            for method in ['save_gateway', 'start', 'apply', 'set', 'update_rules', 'update_subscription', 'credentials', 'profile_editor']:
                self.assertEqual(request(method, b'original')['code'], 'CONFIRMATION_REQUIRED', method)
            activation.unlink()
            preparing = directory / 'passgo-owned' / 'preparing'
            preparing.parent.mkdir()
            preparing.touch()
            self.assertEqual(request('save_gateway', b'original')['code'], 'BUSY')
            preparing.unlink()
            self.assertEqual(live.read_bytes(), b'original')
            saved = request('save_gateway', b'original')
            self.assertEqual(saved['code'], 'SAVED_RESTART_FAILED')
            self.assertEqual(saved['revision'], hashlib.sha256(b'candidate').hexdigest())
            self.assertEqual(live.read_bytes(), b'later')
            self.assertEqual(request('save_gateway', b'candidate')['code'], 'GATEWAY_CONFLICT')


class RpcAdmission(unittest.TestCase):
    def test_protocols_are_forwarded_as_individual_arguments(self):
        base = ROOT / '.local/tests'
        base.mkdir(parents=True, exist_ok=True)
        script = (ROOT / 'platforms/openwrt/passgo.rpc').read_text(encoding='utf-8')
        script = script.replace('. /usr/share/libubox/jshn.sh', ':')
        mocks = r'''
json_load() { :; }
json_get_var() {
    case "$2" in
        instance) field=00000000000000000000000000000000 ;;
        generation) field=1 ;; node) field=fixture ;; kind) field=protocol ;;
        strategy) field=manual ;; protocol|value) field="$TEST_KEY" ;;
    esac
    printf -v "$1" '%s' "$field"
}
flock() { :; }
mutate() { printf '%s\n' "$@"; }
'''
        with tempfile.TemporaryDirectory(dir=base) as tmp:
            rpc = Path(tmp) / 'rpc'
            local = Path(tmp).resolve().as_posix()
            if os.name == 'nt':
                local = '/' + local[0].lower() + local[2:]
            script = script.replace('/var/run', local)
            rpc.write_text(script.replace('case "${1:-}" in', mocks + '\ncase "${1:-}" in', 1), encoding='utf-8', newline='\n')
            for method, args in [('set', ['select', '--strategy', 'manual', '--']), ('test_node', ['test-node', '--', 'fixture'])]:
                for key in (*PROTOCOLS, '', '--bad', 'a b', 'A', 'a' * 65):
                    result = subprocess.run([BASH, str(rpc), 'call', method], input='{}', text=True,
                                            capture_output=True, timeout=10, env=dict(os.environ, TEST_KEY=key))
                    if key in PROTOCOLS:
                        self.assertEqual(result.returncode, 0, result.stderr)
                        self.assertEqual(result.stdout.splitlines(), args + [key], result.stderr)
                    else:
                        self.assertNotIn(args[0], result.stdout.splitlines())

    @unittest.skipUnless(os.name != 'nt' and shutil.which('flock'), 'requires POSIX flock')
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
                return subprocess.run([BASH, str(rpc), 'call', method], input='{}',
                                      text=True, capture_output=True, env=env, timeout=3)
            probe = subprocess.Popen([BASH, str(rpc), 'call', 'test_node'], stdin=subprocess.PIPE,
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
