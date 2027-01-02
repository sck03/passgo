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
    def run_functions(self, body):
        base = ROOT / '.local/tests'
        base.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='router-recovery-', dir=base) as directory:
            local = Path(directory)
            path = local.as_posix()
            if os.name == 'nt':
                path = '/' + path[0].lower() + path[2:]
            source = (ROOT / 'platforms/openwrt/passgo-supervisor').read_text(encoding='utf-8')
            functions = source[source.index('management_event()'):source.index('case "${1:-}" in')]
            functions = functions.replace('/usr/libexec/passgo-log-cron', 'log_maintenance')
            for prefix in ['/etc/passgo', '/etc/config/passgo', '/var/run']:
                functions = functions.replace(prefix, path + prefix)
            prefix = '''set -eu
umask 077
STATE="$TEST_ROOT/state"
CORE=/usr/bin/passgo
CONFIG="$TEST_ROOT/etc/passgo/client.toml"
mkdir -p "$STATE" "$TEST_ROOT/var/run" "$TEST_ROOT/etc/passgo"
monitor_pid= startup_pending=0 core_exit_status=
logger() { printf '%s\\n' "$*" >> "$TEST_ROOT/order"; }
flock() { :; }
log_maintenance() { printf 'LOG_MAINTENANCE %s\\n' "$*" >> "$TEST_ROOT/order"; }
'''
            result = subprocess.run([BASH, '--noprofile', '--norc', '-s'], input=prefix + functions + body,
                text=True, encoding='utf-8', capture_output=True, timeout=30,
                env=dict(os.environ, TEST_ROOT=path))
            evidence = {str(file.relative_to(local)).replace('\\', '/'): file.read_text(encoding='utf-8')
                        for file in local.rglob('*') if file.is_file()}
            return result, evidence

    def test_recovery_failure_is_visible_without_a_successful_stop_event(self):
        for stage in ['network-cleanup', 'core-stop', 'configuration-restore', 'recovery-ownership']:
            with self.subTest(stage=stage):
                body = '''
printf '%s\\n' passgo-00000000000000000000000000000000 > "$STATE/owner"
echo starting > "$STATE/phase"
clear_network() { echo CLEANUP >> "$TEST_ROOT/order"; return 0; }
stop_child() { echo CORE_STOP >> "$TEST_ROOT/order"; return 0; }
resume_pending() { echo RESTORE >> "$TEST_ROOT/order"; return 0; }
'''
                body += {
                    'network-cleanup': 'clear_network() { return 19; }\n',
                    'core-stop': 'stop_child() { return 20; }\n',
                    'configuration-restore': 'resume_pending() { return 21; }\n',
                    'recovery-ownership': 'echo invalid-owner > "$STATE/owner"\n',
                }[stage]
                result, evidence = self.run_functions(body + 'trap finish_run EXIT\nexit 23\n')
                self.assertNotEqual(result.returncode, 0, result.stderr)
                journal = evidence['var/run/passgo-management.log']
                self.assertIn('GATEWAY_RECOVERY_FAILED stage=' + stage, journal)
                self.assertNotIn('GATEWAY_STOPPED', journal)
                self.assertNotIn('GATEWAY_BLOCKED', journal)
                if stage != 'configuration-restore':
                    self.assertIn('state/owner', evidence, 'failed network recovery retains ownership evidence')

    def test_final_stop_is_published_only_after_recovery_and_restoration(self):
        result, evidence = self.run_functions('''
printf '%s\\n' passgo-00000000000000000000000000000000 > "$STATE/owner"
echo starting > "$STATE/phase"
clear_network() { echo CLEANUP >> "$TEST_ROOT/order"; }
stop_child() { echo CORE_STOP >> "$TEST_ROOT/order"; }
resume_pending() { echo RESTORE >> "$TEST_ROOT/order"; }
trap finish_run EXIT
exit 0
''')
        self.assertEqual(result.returncode, 0, result.stderr)
        order = evidence['order']
        self.assertLess(order.index('CLEANUP'), order.index('CORE_STOP'))
        self.assertLess(order.index('CORE_STOP'), order.index('RESTORE'))
        self.assertLess(order.index('RESTORE'), order.index('GATEWAY_STOPPED'))
        self.assertNotIn('state/owner', evidence)

    def test_maintenance_failure_still_recovers_core_network_and_configuration(self):
        result, evidence = self.run_functions('''
printf '%s\\n' passgo-00000000000000000000000000000000 > "$STATE/owner"
echo starting > "$STATE/phase"
log_maintenance() { echo CRON_REMOVE >> "$TEST_ROOT/order"; return 19; }
clear_network() { echo CLEANUP >> "$TEST_ROOT/order"; }
stop_child() { echo CORE_STOP >> "$TEST_ROOT/order"; }
resume_pending() { echo RESTORE >> "$TEST_ROOT/order"; }
trap finish_run EXIT
exit 0
''')
        self.assertNotEqual(result.returncode, 0, result.stderr)
        order = evidence['order']
        self.assertLess(order.index('CRON_REMOVE'), order.index('CLEANUP'))
        self.assertLess(order.index('CORE_STOP'), order.index('RESTORE'))
        self.assertIn('GATEWAY_RECOVERY_FAILED stage=log-maintenance', evidence['var/run/passgo-management.log'])
        self.assertNotIn('GATEWAY_STOPPED', evidence['var/run/passgo-management.log'])

    def test_recovery_without_an_owner_removes_maintenance(self):
        result, evidence = self.run_functions('recover\n[ "$maintenance_status" = 0 ]\n')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(evidence['order'].strip(), 'LOG_MAINTENANCE remove')

    def test_gateway_never_installs_a_schedule_and_retires_owned_jobs_on_failure(self):
        source = (ROOT / 'platforms/openwrt/passgo-supervisor').read_text(encoding='utf-8')
        startup = source[source.index('startup_step core-ready\n'):source.index('# The independent Rust adapter')]
        startup = startup.replace('/usr/libexec/passgo-log-cron', 'log_maintenance')
        for failure in ['health', 'capture', 'maintenance', 'none']:
            with self.subTest(failure=failure):
                body = '''
CORE=core child=101 core_exit_status=0 startup_digest=unchanged tun=passgo0 tag=owned
TABLE=20391 PREF=12010 MARK=0x39000000/0xff000000 ENDPOINT=mock
require_core_alive() { :; }
awk() { echo 202; }
sleep() { :; }
ip() { :; }
nft() { :; }
link_indices() { echo 'passgo0 1'; }
capture_batch() { echo 'owned capture'; }
digest() { echo unchanged; }
start_confirmation() { :; }
jsonfilter() { echo bypass; }
resume_pending() { :; }
core() {
    case "$*" in
        control*) [ FAILURE != health ] ;;
        'openwrt verify') echo CAPTURE_VERIFIED >> "$TEST_ROOT/order"; [ FAILURE != capture ] ;;
        *) return 0 ;;
    esac
}
log_maintenance() {
    echo "LOG_MAINTENANCE $1" >> "$TEST_ROOT/order"
    [ "$1" = remove ] && [ FAILURE != maintenance ]
}
trap finish_run EXIT
'''.replace('FAILURE', failure)
                result, evidence = self.run_functions(body + startup)
                order = evidence['order']
                if failure == 'none':
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertLess(order.index('CAPTURE_VERIFIED'), order.index('LOG_MAINTENANCE remove'))
                    self.assertLess(order.index('LOG_MAINTENANCE remove'), order.index('GATEWAY_READY'))
                else:
                    self.assertNotEqual(result.returncode, 0, result.stderr)
                    self.assertNotIn('GATEWAY_READY', order)
                self.assertNotIn('LOG_MAINTENANCE install', order)
                self.assertIn('LOG_MAINTENANCE remove', order)

    def test_ingress_waits_for_all_devices_without_publishing_a_subset(self):
        body = r'''
CORE=core
startup_digest=fixed
clock=0 attempts=0
digest() { echo fixed; }
monotonic_seconds() { echo "$clock"; }
sleep() { clock=$((clock+$1)); [ "$clock" -lt 100 ] || exit 96; }
core() {
    [ "$1 $2" = 'router-plan --resolve' ] || return 90
    attempts=$((attempts+1))
    if [ "$attempts" -lt "$ready" ]; then echo waiting; else echo ready; fi
}
jsonfilter() {
    case "$(cat "$2"):$4" in
        'ready:@.interfaces[0]') echo br-lan.20 ;;
        'waiting:@.waiting[0]') echo @guest ;;
    esac
}
ready=99
resolve_ingress "$STATE" tag preview
[ "$attempts" = 1 ] && [ "$clock" = 0 ] || exit 91
if resolve_ingress "$STATE" tag review; then exit 92; fi
if resolve_ingress "$STATE" tag validate; then exit 93; fi
startup_pending=1
if resolve_ingress "$STATE" tag run; then exit 94; fi
[ "$(cat "$STATE/preparing")" = ingress ] || exit 98
[ "$clock" -ge 30 ] && [ "$clock" -lt 40 ] || exit 95
startup_pending=0
ready=$((attempts+6))
resolve_ingress "$STATE" tag run
[ "$attempts" = "$ready" ]
[ ! -s "$STATE/preparing" ] || exit 99
touch "$STATE/stop"
ready=999
if resolve_ingress "$STATE" tag run; then exit 97; fi
'''
        result, evidence = self.run_functions(body)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('interface-wait', evidence['order'])
        self.assertNotIn('GATEWAY_READY', evidence['order'])

    def test_init_removes_maintenance_when_disabled_and_fences_stop_first(self):
        source = (ROOT / 'platforms/openwrt/passgo.init').read_text(encoding='utf-8')
        source = source.replace('/usr/libexec/passgo-log-cron', 'log_maintenance')
        source = source.replace('/var/run/passgo-owned', '"$STATE"')
        body = '''
config_load() { :; }
config_get_bool() { eval "$1=0"; }
'''+source+'''
start_service
log_maintenance() { [ "$1" = remove ] && [ -f "$STATE/stop" ]; }
stop_service
'''
        result, evidence = self.run_functions(body)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(evidence['order'].strip(), 'LOG_MAINTENANCE remove')
        self.assertIn('state/stop', evidence)

    def test_fail_closed_recovery_reports_blocked_instead_of_cleared(self):
        result, evidence = self.run_functions('''
printf '%s\\n' passgo-00000000000000000000000000000000 > "$STATE/owner"
echo active > "$STATE/phase"
echo block > "$STATE/failure"
nft() { [ "$1" = -f ]; }
capture_batch() { echo 'mock owned capture'; }
clear_network() { [ "$1" = keep_capture ]; }
stop_child() { :; }
resume_pending() { :; }
trap finish_run EXIT
exit 0
''')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('GATEWAY_BLOCKED stage=recovery-complete', evidence['var/run/passgo-management.log'])
        self.assertNotIn('GATEWAY_STOPPED', evidence['var/run/passgo-management.log'])
        self.assertEqual(evidence['state/phase'].strip(), 'blocked')

    def test_actual_core_exit_is_separate_from_supervisor_failure(self):
        for code in [0, 7, 23]:
            with self.subTest(code=code):
                result, evidence = self.run_functions('''
resume_pending() { :; }
startup_failure=CORE_EXITED startup_stage=core-ready
(exit CODE) &
child=$!
while kill -0 "$child" 2>/dev/null; do sleep 0.01; done
if require_core_alive; then exit 99; fi
trap finish_run EXIT
exit 1
'''.replace('CODE', str(code)))
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn('CORE_EXITED stage=core-ready supervisor_exit_status=1 core_exit_status=' + str(code),
                    evidence['var/run/passgo-management.log'])

    def test_missing_component_is_allowlisted_without_raw_error_output(self):
        result, evidence = self.run_functions('''
if management_event error GATEWAY_FAILED preflight 256; then exit 99; fi
if management_event error GATEWAY_FAILED preflight 1 private-token-fixture; then exit 99; fi
if management_event error GATEWAY_FAILED preflight 1 '' private-token-fixture; then exit 99; fi
command() { [ "$2" != nft ]; }
resume_pending() { :; }
if prepare "$STATE" passgo-00000000000000000000000000000000; then exit 99; fi
trap finish_run EXIT
exit 1
''')
        self.assertEqual(result.returncode, 1, result.stderr)
        journal = evidence['var/run/passgo-management.log']
        self.assertIn('MISSING_DEPENDENCY stage=dependencies supervisor_exit_status=1 component=nft', journal)
        self.assertNotIn('private-token-fixture', journal)

    def test_failed_route_cleanup_requires_owned_objects_to_be_absent(self):
        for mode in ['rule-stuck', 'route-stuck', 'query-failed', 'route-query-failed', 'absent', 'interface-gone', 'empty-table']:
            with self.subTest(mode=mode):
                result, evidence = self.run_functions('''
TABLE=20391 PREF=12010 MARK=0x39000000/0xff000000
printf '%s\\n' passgo-00000000000000000000000000000000 > "$STATE/owner"
echo starting > "$STATE/phase"
echo passgo0 > "$STATE/tun"
nft() {
    case "$*" in 'list tables'|'-a list chain inet fw4 forward') return 0 ;; *) return 1 ;; esac
}
ip() {
    printf '%s\\n' "$*" >> "$TEST_ROOT/ip-calls"
    case "$*" in
        '-4 rule del priority 12010 fwmark 0x39000000/0xff000000 lookup 20391 protocol 242'|'-6 rule del priority 12010 fwmark 0x39000000/0xff000000 lookup 20391 protocol 242'|'-4 route del table 20391 default dev passgo0 proto 242'|'-6 route del table 20391 default dev passgo0 proto 242') return 2 ;;
        '-4 rule show priority 12010 fwmark 0x39000000/0xff000000 lookup 20391 protocol 242'|'-6 rule show priority 12010 fwmark 0x39000000/0xff000000 lookup 20391 protocol 242')
            [ MODE != query-failed ] || return 3
            if [ MODE = rule-stuck ]; then echo '12010: from all fwmark 0x39000000/0xff000000 lookup 20391 proto 242'; fi ;;
        '-4 -N -o route show table all exact default proto 242'|'-6 -N -o route show table all exact default proto 242')
            [ MODE != route-query-failed ] || return 3
            case MODE in
                route-stuck) echo 'default dev passgo0 table 20391 scope link' ;;
                interface-gone) echo 'default dev unrelated0 table 20391 scope link' ;;
                empty-table) echo 'default dev passgo0 table 20392 scope link' ;;
            esac ;;
        *) echo 'unexpected network operation' >&2; return 99 ;;
    esac
}
stop_child() { :; }
resume_pending() { :; }
trap finish_run EXIT
exit 0
'''.replace('MODE', mode))
                self.assertIn('var/run/passgo-management.log', evidence, result.stderr)
                journal = evidence['var/run/passgo-management.log']
                if mode in ['absent', 'interface-gone', 'empty-table']:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertIn('GATEWAY_STOPPED', journal, 'repeated cleanup remains idempotent')
                else:
                    self.assertNotEqual(result.returncode, 0, result.stderr)
                    self.assertIn('GATEWAY_RECOVERY_FAILED stage=network-cleanup', journal)
                    self.assertNotIn('GATEWAY_STOPPED', journal)
                    self.assertIn('state/owner', evidence)
                self.assertNotIn('unexpected network operation', result.stderr)

    def test_nft_cleanup_checks_enumeration_deletion_and_readback(self):
        failures = ['table-list-failed', 'table-query-failed', 'table-delete-failed',
                    'table-readback-failed', 'table-stuck', 'forward-list-failed',
                    'forward-delete-failed', 'forward-readback-failed', 'forward-stuck',
                    'invalid-handle']
        for mode in failures + ['owned', 'absent']:
            with self.subTest(mode=mode):
                result, evidence = self.run_functions('''
TABLE=20391 PREF=12010 MARK=0x39000000/0xff000000
printf '%s\\n' passgo-00000000000000000000000000000000 > "$STATE/owner"
echo starting > "$STATE/phase"
echo passgo0 > "$STATE/tun"
nft() {
    printf '%s\\n' "$*" >> "$TEST_ROOT/nft-calls"
    case "$*" in
        'list tables')
            [ MODE != table-list-failed ] || return 71
            if [ -f "$TEST_ROOT/table-deleted" ]; then
                [ MODE != table-readback-failed ] || return 72
                [ MODE != table-stuck ] || echo 'table inet passgo_capture'
            elif [ MODE != absent ]; then echo 'table inet passgo_capture'; fi ;;
        'list table inet passgo_capture')
            [ MODE != table-query-failed ] || return 73
            printf 'table inet passgo_capture { comment "%s"; }\\n' "$tag" ;;
        'delete table inet passgo_capture')
            [ MODE != table-delete-failed ] || return 74
            : > "$TEST_ROOT/table-deleted" ;;
        '-a list chain inet fw4 forward')
            [ MODE != forward-list-failed ] || return 75
            if [ -f "$TEST_ROOT/forward-deleted" ]; then
                [ MODE != forward-readback-failed ] || return 76
                [ MODE != forward-stuck ] || printf 'accept comment "%s" # handle 17\\n' "$tag"
            elif [ MODE != absent ]; then
                if [ MODE = invalid-handle ]; then printf 'accept comment "%s"\\n' "$tag"
                else printf 'accept comment "%s" # handle 17\\naccept comment "%s" # handle 18\\n' "$tag" "$tag"; fi
            fi
            echo 'accept comment "unrelated-owner" # handle 99' ;;
        'delete rule inet fw4 forward handle 17')
            [ MODE != forward-delete-failed ] || return 77
            : > "$TEST_ROOT/forward-deleted" ;;
        'delete rule inet fw4 forward handle 18') : ;;
        *) echo 'unexpected network operation' >&2; return 99 ;;
    esac
}
ip() { :; }
stop_child() { :; }
resume_pending() { :; }
trap finish_run EXIT
exit 0
'''.replace('MODE', mode))
                journal = evidence.get('var/run/passgo-management.log', '')
                self.assertNotIn('unexpected network operation', result.stderr)
                if mode in failures:
                    self.assertNotEqual(result.returncode, 0, result.stderr)
                    self.assertIn('GATEWAY_RECOVERY_FAILED stage=network-cleanup', journal)
                    self.assertNotIn('GATEWAY_STOPPED', journal)
                    self.assertIn('state/owner', evidence)
                else:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertIn('GATEWAY_STOPPED', journal)
                    self.assertNotIn('state/owner', evidence)
                calls = evidence['nft-calls']
                self.assertNotIn('delete rule inet fw4 forward handle 99', calls)
                if mode == 'owned':
                    self.assertIn('delete rule inet fw4 forward handle 17', calls)
                    self.assertIn('delete rule inet fw4 forward handle 18', calls)

    def test_capture_replacement_requires_checked_ownership_and_block_readback(self):
        capture_failures = ['list-failed', 'query-failed', 'foreign', 'apply-failed', 'create-race']
        readback_failures = ['readback-failed', 'missing-after-apply', 'foreign-after-apply']
        for mode in capture_failures + readback_failures + ['owned', 'absent']:
            with self.subTest(mode=mode):
                result, evidence = self.run_functions('''
TABLE=20391 PREF=12010 MARK=0x39000000/0xff000000
printf '%s\\n' passgo-00000000000000000000000000000000 > "$STATE/owner"
echo active > "$STATE/phase"
echo block > "$STATE/failure"
echo passgo0 > "$STATE/tun"
printf 'table inet passgo_capture {\\n comment "passgo-00000000000000000000000000000000"\\n chain selected { drop; }\\n}\\n' > "$STATE/blocked.nft"
nft() {
    printf '%s\\n' "$*" >> "$TEST_ROOT/nft-calls"
    case "$*" in
        'list tables')
            [ MODE != list-failed ] || return 51
            if [ -f "$TEST_ROOT/applied" ]; then
                [ MODE != readback-failed ] || return 52
                [ MODE != missing-after-apply ] || return 0
                echo 'table inet passgo_capture'
            elif [ MODE != absent ] && [ MODE != create-race ]; then
                echo 'table inet passgo_capture'
            fi ;;
        'list table inet passgo_capture')
            [ MODE != query-failed ] || return 53
            if [ MODE = foreign ] || { [ MODE = foreign-after-apply ] && [ -f "$TEST_ROOT/applied" ]; }; then
                echo 'table inet passgo_capture { comment "unrelated-owner"; }'
            else printf 'table inet passgo_capture { comment "%s"; }\\n' "$tag"; fi ;;
        '-f '*)
            cp "$2" "$TEST_ROOT/applied-batch"
            [ MODE != apply-failed ] || return 54
            if [ MODE = create-race ]; then
                # Model nft rejecting exclusive creation after another owner
                # introduced the table between enumeration and atomic commit.
                [ "$(head -n 1 "$2")" = 'create table inet passgo_capture {' ] || return 99
                return 55
            fi
            : > "$TEST_ROOT/applied" ;;
        '-a list chain inet fw4 forward') echo 'accept comment "unrelated-owner" # handle 99' ;;
        *) echo 'unexpected network operation' >&2; return 99 ;;
    esac
}
ip() { :; }
stop_child() { : > "$TEST_ROOT/core-stopped"; }
resume_pending() { :; }
trap finish_run EXIT
exit 0
'''.replace('MODE', mode))
                journal = evidence.get('var/run/passgo-management.log', '')
                self.assertNotIn('unexpected network operation', result.stderr)
                self.assertIn('state/owner', evidence)
                self.assertNotIn('GATEWAY_STOPPED', journal)
                if mode in capture_failures + readback_failures:
                    self.assertNotEqual(result.returncode, 0, result.stderr)
                    stage = 'capture-block' if mode in capture_failures else 'network-cleanup'
                    self.assertIn('GATEWAY_RECOVERY_FAILED stage=' + stage, journal)
                    self.assertNotIn('GATEWAY_BLOCKED', journal)
                    self.assertNotIn('core-stopped', evidence)
                    self.assertEqual(evidence['state/phase'].strip(), 'active')
                else:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertIn('GATEWAY_BLOCKED', journal)
                    self.assertIn('core-stopped', evidence)
                    self.assertEqual(evidence['state/phase'].strip(), 'blocked')
                if mode in ['list-failed', 'query-failed', 'foreign']:
                    self.assertNotIn('applied-batch', evidence)
                else:
                    batch = evidence['applied-batch'].splitlines()
                    if mode in ['absent', 'create-race']:
                        self.assertEqual(batch[0], 'create table inet passgo_capture {')
                        self.assertNotIn('delete table inet passgo_capture', batch)
                    else:
                        self.assertEqual(batch[:2], ['delete table inet passgo_capture',
                                                    'create table inet passgo_capture {'])
                    self.assertEqual(sum(line.startswith(('create table ', 'table ')) for line in batch), 1)
                    self.assertIn(' comment "passgo-00000000000000000000000000000000"', batch)
                self.assertNotIn('delete rule', evidence['nft-calls'])

    def test_capture_rejects_an_unexpected_table_declaration(self):
        for declaration in ['', 'table inet foreign {', 'create table inet passgo_capture {',
                            'table inet passgo_capture { chain selected { drop; } }']:
            with self.subTest(declaration=declaration):
                result, evidence = self.run_functions('''
nft() {
    case "$*" in
        'list tables') return 0 ;;
        '-f '*) echo applied > "$TEST_ROOT/applied" ;;
        *) return 99 ;;
    esac
}
printf '%s\\n' DECLARATION > "$STATE/active.nft"
capture_batch "$STATE/active.nft" > "$STATE/transition.nft"
nft -f "$STATE/transition.nft"
'''.replace('DECLARATION', shlex.quote(declaration)))
                self.assertNotEqual(result.returncode, 0, result.stderr)
                self.assertNotIn('applied', evidence)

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
mock_maintenance() { echo "maintenance $1"; [ "$1" = remove ]; }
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
                self.assertEqual(result.stdout.splitlines(), ['maintenance remove', 'rpcd restart'] + calls)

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
                (local / 'etc/passgo/confirmed.slot').write_text('0\n')
                (local / 'etc/passgo/confirmed-0.uci').write_text('working-uci')
                (local / 'etc/passgo/confirmed-0.toml').write_text('working-toml')
                digest = hashlib.sha256((
                    hashlib.sha256(b'working-toml').hexdigest() + '  ' + path + '/etc/passgo/client.toml\n' +
                    hashlib.sha256(b'working-uci').hexdigest() + '  ' + path + '/etc/config/passgo\n'
                ).encode()).hexdigest()
                (local / 'etc/passgo/confirmed-0').write_text(digest)
            script = (ROOT / 'platforms/openwrt/passgo-supervisor').read_text(encoding='utf-8')
            script = script.replace('. /usr/share/libubox/jshn.sh', ':')
            script = script.replace('/etc/init.d/passgo reload', 'mock_reload')
            script = script.replace('/usr/libexec/passgo-log-cron', 'mock_maintenance')
            script = script.replace('/proc/sys/kernel/random/uuid', path + '/uuid')
            for prefix in ['/etc/passgo', '/etc/config/passgo', '/var/run']:
                script = script.replace(prefix, path + prefix)
            mocks = '''
flock() { return 0; }
mock_maintenance() { echo "maintenance $1" >> "$TEST_ROOT/events"; [ "$1" = remove ]; }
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
            self.assertIn('GATEWAY_FAILED stage=preflight supervisor_exit_status=23', journal)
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
            self.assertIn('CORE_EXITED stage=core-ready supervisor_exit_status=7', lines[-1])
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

