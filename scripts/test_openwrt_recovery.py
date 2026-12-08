"""Exercise production ownership checks with isolated sysfs and mocked networking."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
BASH = shutil.which('bash') or str(Path(shutil.which('git')).parent.parent / 'bin/bash.exe')


class NetworkRecovery(unittest.TestCase):
    def setUp(self):
        base = ROOT / '.local/tests'
        base.mkdir(parents=True, exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(prefix='router-recovery-', dir=base)
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        path = self.root.as_posix()
        if os.name == 'nt':
            path = '/' + path[0].lower() + path[2:]
        for name, index in [('pgtest', 7), ('br-lan', 8)]:
            directory = self.root / name
            directory.mkdir()
            (directory / 'ifindex').write_text(str(index) + '\n', newline='\n')
        script = (ROOT / 'platforms/openwrt/passgo-supervisor').read_text()
        self.script = script.split('case "${1:-}" in')[0].replace('. /usr/share/libubox/jshn.sh', ':')
        self.script = self.script.replace('/sys/class/net', path)
        self.script += "\ntun=pgtest; interfaces=br-lan; tag=passgo-test; expected_links=$(link_indices)\n"
        self.script += r'''rules=2
capture=1
route=1
policy4='12010: from all fwmark 0x39000000/0xff000000 lookup 20391 proto 242'
policy6=$policy4
nft() {
    case "$*" in
        'list chain inet fw4 forward')
            i=0; while [ "$i" -lt "$rules" ]; do
                printf 'accept comment "%s"\n' "$tag"; i=$((i + 1))
            done ;;
        'list table inet passgo_capture') [ "$capture" = 1 ] && printf 'comment "%s"\n' "$tag" ;;
        *) echo 'unexpected network mutation' >&2; exit 90 ;;
    esac
}
ip() {
    case "$*" in
        '-4 route show table 20391 proto 242'|'-6 route show table 20391 proto 242')
            [ "$route" = 1 ] && echo 'default dev pgtest proto 242 scope link' ;;
        '-4 -o -N -d rule show priority 12010') printf '%s\n' "$policy4" ;;
        '-6 -o -N -d rule show priority 12010') printf '%s\n' "$policy6" ;;
        *) echo 'unexpected network mutation' >&2; exit 90 ;;
    esac
}
'''

    def check(self, change, expected):
        script = self.script + change + '\nif network_intact; then echo OK; else echo "$failure_reason"; fi\n'
        result = subprocess.run([BASH, '--noprofile', '--norc', '-s'], input=script,
                                text=True, capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), expected)

    def test_intact_state_is_read_only(self):
        self.check('', 'OK')

    def test_fw4_reload_removes_owned_forward_rules(self):
        self.check('rules=0', 'FW4_RULES_CHANGED')

    def test_missing_or_replaced_capture_is_not_accepted(self):
        self.check('capture=0', 'CAPTURE_OWNERSHIP_CHANGED')

    def test_recreated_lan_and_tun_require_recovery(self):
        for name in ['br-lan', 'pgtest']:
            with self.subTest(device=name):
                # Change the fixture after taking the initial identity snapshot.
                path = (self.root / name / 'ifindex').as_posix()
                self.check(f"echo 91 > '{path}'", 'INTERFACE_CHANGED')
                (self.root / name / 'ifindex').write_text(('8' if name == 'br-lan' else '7') + '\n', newline='\n')

    def test_route_loss_is_not_a_healthy_core(self):
        self.check('route=0', 'TUN_ROUTE_MISSING')

    def test_policy_loss_mutation_and_duplicates_require_recovery(self):
        for family in [4, 6]:
            for value in ['', '12010: from all lookup main proto 242',
                          '12010: from all fwmark 0x39000000/0xff000000 lookup 20391 proto 241',
                          '12010: from all fwmark 0x39000000/0xff000000 lookup 20391 proto 242\n12010: from all lookup main']:
                with self.subTest(family=family, value=value):
                    self.check(f"policy{family}='{value}'", 'POLICY_RULE_CHANGED')

    def test_vlan_and_underscore_devices_match_the_planner(self):
        for name in ['br_guest', 'br-lan.20']:
            directory = self.root / name
            directory.mkdir()
            (directory / 'ifindex').write_text('19\n', newline='\n')
            self.check(f'interfaces={name}; expected_links=$(link_indices)', 'OK')
        for name in ['../escape', '.', '..', 'too-long-interface', 'br;lan']:
            self.check(f"interfaces='{name}'", 'INTERFACE_CHANGED')


if __name__ == '__main__':
    unittest.main()
