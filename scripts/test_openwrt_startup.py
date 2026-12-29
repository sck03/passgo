"""Execute the real supervisor with isolated paths and mocked OS commands."""
import os
import hashlib
from pathlib import Path
import shutil
import shlex
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
BASH = shutil.which('bash') or str(Path(shutil.which('git')).parent.parent / 'bin/bash.exe')

class StartupRollback(unittest.TestCase):
    def test_post_upgrade_starts_only_an_enabled_valid_configuration(self):
        script = (ROOT / 'platforms/openwrt/post-install').read_text(encoding='utf-8')
        # The pre-upgrade hook has already removed the procd instance. A
        # second stop via restart would report a missing service to ubus.
        script = script.replace('/etc/init.d/passgo', 'mock_service')
        script = script.replace('/usr/libexec/passgo-supervisor', 'mock_supervisor')
        script = script.replace('/usr/libexec/passgo-log-cron', 'mock_maintenance')
        script = script.replace('/etc/init.d/rpcd', 'mock_rpcd')
        mocks = '''
unset IPKG_INSTROOT
mkdir() { :; }
chmod() { :; }
rm() { :; }
mock_maintenance() { :; }
mock_rpcd() { echo "rpcd $1"; return "$RPCD_CODE"; }
uci() { echo "$ENABLED"; }
mock_supervisor() { echo "$1"; return "$VALIDATE_CODE"; }
mock_service() { echo "$1"; return "$START_CODE"; }
'''
        cases = [
            ('0', '0', '0', '0', [], 0),
            ('1', '25', '0', '0', [], 25),
            ('1', '0', '23', '0', ['validate'], 23),
            ('1', '0', '0', '24', ['validate', 'start'], 24),
            ('1', '0', '0', '0', ['validate', 'start'], 0),
        ]
        for enabled, rpcd, validate, start, calls, expected in cases:
            with self.subTest(enabled=enabled, rpcd=rpcd, validate=validate, start=start):
                result = subprocess.run(
                    [BASH, '--noprofile', '--norc', '-s'], input=mocks + script,
                    env=dict(os.environ, ENABLED=enabled, RPCD_CODE=rpcd, VALIDATE_CODE=validate, START_CODE=start),
                    text=True, capture_output=True, timeout=10)
                self.assertEqual(result.returncode, expected, result.stderr)
                self.assertEqual(result.stdout.splitlines(), ['rpcd restart'] + calls)

    def test_upgrade_recovers_without_a_legacy_helper_and_rejects_a_failed_helper(self):
        base = ROOT / '.local/tests'
        base.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='legacy-upgrade-', dir=base) as directory:
            helper = Path(directory) / 'log-cron.sh'
            local = helper.as_posix()
            if os.name == 'nt':
                local = '/' + local[0].lower() + local[2:]
            script = (ROOT / 'platforms/openwrt/pre-deinstall').read_text(encoding='utf-8')
            script = script.replace('/usr/libexec/passgo-log-cron', shlex.quote(local))
            script = script.replace('/etc/init.d/passgo stop', 'mock_stop').replace('/usr/libexec/passgo-supervisor recover', 'mock_recover')
            script = script.replace('set -eu', 'set -eu\nmock_stop() { :; }; mock_recover() { echo RECOVERED; }; sleep() { :; }')
            for state in ('absent', 'present', 'failed'):
                if state != 'absent':
                    helper.write_text('#!/bin/sh\n[ "$*" = remove ] || exit 98\n' + ('echo LOG_CLEANED\n' if state == 'present' else 'exit 97\n'), encoding='utf-8')
                    helper.chmod(0o700)
                result = subprocess.run([BASH,'--noprofile','--norc','-s'],input=script,text=True,capture_output=True,timeout=10)
                self.assertEqual(result.returncode, 97 if state == 'failed' else 0, result.stderr)
                self.assertEqual('RECOVERED' in result.stdout, state != 'failed')
                self.assertEqual('LOG_CLEANED' in result.stdout, state == 'present')

    def test_package_recovery_runs_when_procd_has_no_instance(self):
        script=(ROOT/'platforms/openwrt/pre-deinstall').read_text(encoding='utf-8')
        script=script.replace('[ -e /usr/libexec/passgo-log-cron ] || [ -L /usr/libexec/passgo-log-cron ]','[ "${LEGACY_INSTALL:-0}" != 1 ]')
        script=script.replace('/etc/init.d/passgo stop','mock_stop').replace('/usr/libexec/passgo-supervisor recover','mock_recover')
        script=script.replace('/usr/libexec/passgo-log-cron remove','mock_log_cron remove')
        script=script.replace('set -eu','set -eu\nmock_log_cron() { [ "$*" = remove ] || exit 98; echo LOG_CRON_REMOVED >&2; }')
        script=script.replace('set -eu','set -eu\nmock_stop() { return 1; }\nsleep() { :; }\nmock_recover() { echo RECOVERED; return "${RECOVERY_CODE:-0}"; }')
        for legacy in ['0','1']:
            for code in ['0','1']:
                result=subprocess.run([BASH,'--noprofile','--norc','-s'],input=script,text=True,capture_output=True,
                    env=dict(os.environ,RECOVERY_CODE=code,LEGACY_INSTALL=legacy),timeout=10)
                self.assertEqual(result.returncode,int(code),result.stderr)
                if legacy == '0':
                    self.assertIn('LOG_CRON_REMOVED',result.stderr)
                else:
                    self.assertNotIn('LOG_CRON_REMOVED',result.stderr)
                self.assertIn('RECOVERED',result.stdout)

    def test_package_recovery_waits_for_a_terminating_supervisor(self):
        script=(ROOT/'platforms/openwrt/pre-deinstall').read_text(encoding='utf-8').replace('/etc/init.d/passgo stop','mock_stop').replace('/usr/libexec/passgo-supervisor recover','mock_recover')
        script=script.replace('[ -e /usr/libexec/passgo-log-cron ] || [ -L /usr/libexec/passgo-log-cron ]','true')
        script=script.replace('/usr/libexec/passgo-log-cron remove','mock_log_cron remove')
        script=script.replace('set -eu','set -eu\nmock_log_cron() { [ "$*" = remove ] || exit 98; echo LOG_CRON_REMOVED >&2; }')
        script=script.replace('set -eu','set -eu\nattempts=0\nmock_stop() { return 0; }\nsleep() { :; }\nmock_recover() { attempts=$((attempts+1)); [ "$attempts" -ge 3 ] && echo RECOVERED; }')
        result=subprocess.run([BASH,'--noprofile','--norc','-s'],input=script,text=True,capture_output=True,timeout=10)
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertIn('LOG_CRON_REMOVED',result.stderr)
        self.assertEqual(result.stdout.strip(),'RECOVERED')

    def run_failure(self, confirmed):
        base = ROOT / '.local/tests'
        base.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='router-startup-', dir=base) as directory:
            local = Path(directory)
            path = local.as_posix()
            if os.name == 'nt':
                path = '/' + path[0].lower() + path[2:]
            (local / 'etc/config').mkdir(parents=True)
            (local / 'etc/passgo').mkdir()
            (local / 'var/run').mkdir(parents=True)
            (local / 'uuid').write_text('00000000-0000-0000-0000-000000000001\n')
            (local / 'etc/config/passgo').write_text('candidate-uci')
            (local / 'etc/passgo/client.toml').write_text('candidate-toml')
            if confirmed:
                (local / 'etc/passgo/confirmed.uci').write_text('working-uci')
                (local / 'etc/passgo/confirmed.toml').write_text('working-toml')
                digest = hashlib.sha256((
                    hashlib.sha256(b'working-toml').hexdigest() + '  ' + path + '/etc/passgo/client.toml\n' +
                    hashlib.sha256(b'working-uci').hexdigest() + '  ' + path + '/etc/config/passgo\n'
                ).encode()).hexdigest()
                (local / 'etc/passgo/confirmed').write_text(digest)
            script = (ROOT / 'platforms/openwrt/passgo-supervisor').read_text(encoding='utf-8')
            script = script.replace('. /usr/share/libubox/jshn.sh', ':')
            script = script.replace('/etc/init.d/passgo reload', 'mock_reload')
            script = script.replace('/proc/sys/kernel/random/uuid', path + '/uuid')
            for prefix in ['/etc/passgo', '/etc/config/passgo', '/var/run']:
                script = script.replace(prefix, path + prefix)
            mocks = '''
flock() { return 0; }
uci() {
    case "$*" in
        '-q get passgo.main.enabled') echo 1 ;;
        'set passgo.main.enabled=0') echo disabled > "$TEST_ROOT/disabled" ;;
    esac
}
logger() { echo "$*" >> "$TEST_ROOT/events"; }
mock_reload() { echo reload >> "$TEST_ROOT/events"; }
prepare() { return 23; }
'''
            script = script.replace('case "${1:-}" in', mocks + '\ncase "${1:-}" in', 1)
            env = dict(os.environ, TEST_ROOT=path)
            result = subprocess.run([BASH, '--noprofile', '--norc', '-s', '--', 'run'],
                                    input=script, text=True, encoding='utf-8', capture_output=True, env=env)
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertIn('previous configuration restored', (local / 'events').read_text(encoding='utf-8'))
            journal = (local / 'var/run/passgo-management.log').read_text(encoding='utf-8')
            self.assertIn('GATEWAY_STAGE stage=preflight', journal)
            self.assertIn('GATEWAY_FAILED stage=preflight exit_status=23', journal)
            self.assertIn('GATEWAY_ROLLBACK stage=startup-failed', journal)
            self.assertNotIn('candidate-toml', journal)
            if confirmed:
                self.assertEqual((local / 'etc/config/passgo').read_text(encoding='utf-8'), 'working-uci')
                self.assertEqual((local / 'etc/passgo/client.toml').read_text(encoding='utf-8'), 'working-toml')
            else:
                self.assertTrue((local / 'disabled').is_file())

    def test_early_failure_restores_confirmed_pair(self):
        self.run_failure(True)

    def test_first_install_failure_disables_unconfirmed_capture(self):
        self.run_failure(False)

    def test_management_journal_is_bounded_and_rejects_symlinks(self):
        base = ROOT / '.local/tests'
        base.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='router-log-', dir=base) as directory:
            local = Path(directory)
            path = local.as_posix()
            if os.name == 'nt':
                path = '/' + path[0].lower() + path[2:]
            script = (ROOT / 'platforms/openwrt/passgo-supervisor').read_text(encoding='utf-8')
            functions = script[script.index('management_event()'):script.index('pair_digest()')]
            functions = functions.replace('/var/run', path)
            journal = local / 'passgo-management.log'
            journal.write_text('old event\n' * 100, encoding='utf-8')
            result = subprocess.run([BASH, '--noprofile', '--norc', '-s'],
                input='set -e\numask 077\nlogger() { :; }\nflock() { :; }\n' + functions + '\nmanagement_event error CORE_EXITED core-ready 7\n',
                text=True, encoding='utf-8', capture_output=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            lines = journal.read_text(encoding='utf-8').splitlines()
            self.assertEqual(len(lines), 80)
            self.assertIn('CORE_EXITED stage=core-ready exit_status=7', lines[-1])
            # Shell-side link creation works under Git Bash without Windows
            # symlink privileges; verify refusal in the same environment.
            result = subprocess.run([BASH, '--noprofile', '--norc', '-s'],
                input='set -e\nlogger() { :; }\nflock() { :; }\n' + functions +
                    '\nrm -f ' + shlex.quote(path + '/passgo-management.log') +
                    '\nln -s missing ' + shlex.quote(path + '/passgo-management.log') +
                    '\nmanagement_event info GATEWAY_READY capture-active\n',
                text=True, capture_output=True, timeout=10)
            self.assertNotEqual(result.returncode, 0)

if __name__ == '__main__':
    unittest.main()

