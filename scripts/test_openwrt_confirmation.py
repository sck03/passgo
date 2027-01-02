"""Fault injection against the real confirmation and restoration shell functions."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
BASH = shutil.which('bash') or str(Path(shutil.which('git')).parent.parent / 'bin/bash.exe')


class Confirmation(unittest.TestCase):
    def setUp(self):
        base = ROOT / '.local/tests'
        base.mkdir(parents=True, exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(prefix='router-confirm-', dir=base)
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.path = self.root.as_posix()
        if os.name == 'nt':
            self.path = '/' + self.path[0].lower() + self.path[2:]
        for directory in ['etc/config', 'etc/passgo', 'var/run/passgo-owned', 'proc/sys/kernel/random']:
            (self.root / directory).mkdir(parents=True)
        text = (ROOT / 'platforms/openwrt/passgo-supervisor').read_text(encoding='utf-8')
        self.script = text.split('case "${1:-}" in')[0].replace('. /usr/share/libubox/jshn.sh', ':')
        for prefix in ['/etc/passgo', '/etc/config/passgo', '/var/run', '/proc']:
            self.script = self.script.replace(prefix, self.path + prefix)
        # No privileged networking or host filesystem changes are possible here.
        self.script += '\nflock() { :; }\nsync() { :; }\nuci() { echo disabled > "$STATE/disabled"; }\n'
        self.script += '\nCORE=core\ncore() { [ "$*" = "openwrt check-interfaces" ] && [ ! -f "$STATE/moved" ]; }\n'
        (self.root / 'proc/uptime').write_text('1000.00 0.00\n', newline='\n')
        (self.root / 'proc/sys/kernel/random/boot_id').write_text('test-boot\n', newline='\n')
        (self.root / 'proc/sys/kernel/random/uuid').write_text('a' * 32 + '\n', newline='\n')
        self.run_shell('echo passgo-00000000000000000000000000000000 > "$STATE/owner"; echo active > "$STATE/phase"; start_confirmation')
        self.candidate('old')
        self.run_shell('commit_confirmed "$(cat "$STATE/activation")"')

    def candidate(self, value):
        (self.root / 'etc/config/passgo').write_text(value + '-uci')
        (self.root / 'etc/passgo/client.toml').write_text(value + '-toml')
        self.run_shell('digest > "$STATE/digest"; rm -f "$STATE/confirmed"')

    def run_shell(self, command, expected=0):
        result = subprocess.run([BASH, '--noprofile', '--norc', '-s'],
                                input=self.script + command + '\n', text=True, encoding='utf-8', capture_output=True)
        self.assertEqual(result.returncode, expected, result.stderr)
        return result.stdout.strip()

    @staticmethod
    def interruption(step):
        return f'''
steps=0
step() {{ steps=$((steps + 1)); [ "$steps" -ne {step} ] || exit 97; }}
cp() {{ step; command cp "$@"; }}
mv() {{ step; command mv "$@"; }}
sync() {{ step; }}
'''

    def test_activation_cannot_be_replayed_across_restarts_or_after_confirmation(self):
        self.run_shell('commit_confirmed ' + 'a' * 32, 1)
        self.candidate('new')
        (self.root / 'proc/sys/kernel/random/uuid').write_text('b' * 32 + '\n', newline='\n')
        self.run_shell('start_confirmation')
        self.run_shell('commit_confirmed', 1)
        self.run_shell('commit_confirmed ' + 'a' * 32, 1)
        self.run_shell('commit_confirmed ' + 'b' * 32)
        self.run_shell('commit_confirmed ' + 'b' * 32, 1)

    def test_rebinding_during_confirmation_never_publishes_stale_generation(self):
        self.candidate('moved')
        self.run_shell('touch "$STATE/moved"; commit_confirmed "$(cat "$STATE/activation")"', 1)
        self.assertFalse((self.root / 'var/run/passgo-owned/confirmed').exists())
        self.run_shell('restore_confirmed')
        self.assertEqual((self.root / 'etc/config/passgo').read_text(), 'old-uci')

    def test_confirmation_interrupted_at_every_io_boundary(self):
        # Two copies, two flushes, atomic pointer rename, final flush.
        for step in range(1, 7):
            with self.subTest(step=step):
                self.candidate('old')
                self.run_shell('commit_confirmed "$(cat "$STATE/activation")"')
                self.candidate('new')
                self.run_shell(self.interruption(step) + 'commit_confirmed "$(cat "$STATE/activation")"', 97)
                self.run_shell('restore_confirmed')
                expected = 'new' if step == 6 else 'old'
                self.assertEqual((self.root / 'etc/config/passgo').read_text(encoding='utf-8'), expected + '-uci')
                self.assertEqual((self.root / 'etc/passgo/client.toml').read_text(encoding='utf-8'), expected + '-toml')

    def test_interrupted_restore_resumes_the_same_verified_generation(self):
        for step in range(1, 7):
            with self.subTest(step=step):
                self.candidate('candidate')
                self.run_shell(self.interruption(step) + 'restore_confirmed', 97)
                self.run_shell('restore_confirmed')
                self.assertEqual((self.root / 'etc/config/passgo').read_text(encoding='utf-8'), 'old-uci')
                self.assertEqual((self.root / 'etc/passgo/client.toml').read_text(encoding='utf-8'), 'old-toml')
                self.assertFalse((self.root / 'etc/passgo/restore.pending').exists())

    def test_confirmed_restart_fences_writes_until_preparation_finishes(self):
        self.run_shell('uci() { echo 1; }; begin_activation; [ "$startup_pending" = 0 ]; [ -f "$STATE/preparing" ]')
        self.assertFalse((self.root / 'etc/passgo/activation.pending').exists())
        self.run_shell('resume_pending')
        self.assertFalse((self.root / 'var/run/passgo-owned/preparing').exists())


    def test_manual_stop_finishes_rollback_before_next_offline_save(self):
        self.candidate('unconfirmed')
        (self.root / 'etc/passgo/activation.pending').touch()
        self.run_shell('resume_pending deactivate')
        self.assertTrue((self.root / 'var/run/passgo-owned/disabled').exists())
        self.assertEqual((self.root / 'etc/passgo/client.toml').read_text(), 'old-toml')
        self.candidate('offline')
        self.run_shell('resume_pending')
        self.assertEqual((self.root / 'etc/passgo/client.toml').read_text(), 'offline-toml')

    def test_power_loss_or_upgrade_discards_unconfirmed_generation(self):
        self.candidate('candidate')
        (self.root / 'etc/passgo/activation.pending').touch()
        # Volatile owner/confirmation state does not survive a power cycle.
        for file in (self.root / 'var/run/passgo-owned').iterdir():
            file.unlink()
        self.run_shell('resume_pending')
        self.assertEqual((self.root / 'etc/passgo/client.toml').read_text(encoding='utf-8'), 'old-toml')
        self.assertFalse((self.root / 'etc/passgo/activation.pending').exists())

    def test_confirmation_clears_activation_marker_after_durable_commit(self):
        self.candidate('new')
        (self.root / 'etc/passgo/activation.pending').touch()
        self.run_shell('commit_confirmed "$(cat "$STATE/activation")"')
        self.assertFalse((self.root / 'etc/passgo/activation.pending').exists())
        self.run_shell('resume_pending')
        self.assertEqual((self.root / 'etc/passgo/client.toml').read_text(encoding='utf-8'), 'new-toml')

    def test_corrupt_confirmed_pair_is_never_restored(self):
        (self.root / 'etc/passgo/confirmed-0.toml').write_text('corrupt')
        self.candidate('candidate')
        self.run_shell('restore_confirmed')
        self.assertTrue((self.root / 'var/run/passgo-owned/disabled').exists())
        self.assertEqual((self.root / 'etc/passgo/client.toml').read_text(encoding='utf-8'), 'candidate-toml')

    def test_missing_or_corrupt_slot_never_selects_an_unpublished_pair(self):
        folder = self.root / 'etc/passgo'
        for suffix in ('', '.uci', '.toml'):
            (folder / ('confirmed-0' + suffix)).rename(folder / ('confirmed' + suffix))
        self.candidate('candidate')
        slot = folder / 'confirmed.slot'
        slot.unlink()
        self.run_shell('confirmed_pair', 1)
        for invalid in ('', '2', '../confirmed'):
            slot.write_text(invalid)
            self.run_shell('confirmed_pair', 1)
            self.run_shell('commit_confirmed "$(cat "$STATE/activation")"', 1)
            self.assertEqual(slot.read_text(), invalid)

    def test_partial_copy_failure_does_not_publish_a_generation(self):
        self.candidate('new')
        self.run_shell('cp() { return 28; }; commit_confirmed "$(cat "$STATE/activation")"', 1)
        self.run_shell('restore_confirmed')
        self.assertEqual((self.root / 'etc/passgo/client.toml').read_text(encoding='utf-8'), 'old-toml')

    def test_stop_and_restore_intent_reject_late_confirmation(self):
        for marker in ['var/run/passgo-owned/stop', 'etc/passgo/restore.pending']:
            self.candidate('new')
            (self.root / marker).touch()
            self.run_shell('commit_confirmed "$(cat "$STATE/activation")"', 1)
            (self.root / marker).unlink()
            self.assertEqual((self.root / 'etc/passgo/confirmed.slot').read_text(encoding='utf-8').strip(), '0')

    def test_timeout_rechecks_confirmation_before_owning_rollback(self):
        self.run_shell('rollback_unconfirmed', 1)
        self.assertFalse((self.root / 'var/run/passgo-owned/stop').exists())
        self.candidate('new')
        self.run_shell('rollback_unconfirmed')
        self.assertTrue((self.root / 'var/run/passgo-owned/stop').exists())
        self.run_shell('commit_confirmed "$(cat "$STATE/activation")"', 1)

    def test_wall_clock_changes_do_not_extend_or_expire_confirmation(self):
        self.candidate('new')
        for wall in [1, 9999999999]:
            self.assertEqual(self.run_shell(f'date() {{ echo {wall}; }}; confirmation_remaining'), '90')
            self.run_shell(f'date() {{ echo {wall}; }}; confirmation_open')
        (self.root / 'proc/uptime').write_text('1090.00 0.00\n', newline='\n')
        self.assertEqual(self.run_shell('confirmation_remaining'), '0')
        self.run_shell('commit_confirmed "$(cat "$STATE/activation")"', 1)

    def test_boot_change_corruption_and_future_deadline_fail_closed(self):
        self.candidate('new')
        for deadline in ['other-boot 1090', 'test-boot 999999999999999999999',
                         'test-boot 1090 extra', 'test-boot nope', 'test-boot 1091']:
            (self.root / 'var/run/passgo-owned/deadline').write_text(deadline + '\n', newline='\n')
            self.run_shell('commit_confirmed "$(cat "$STATE/activation")"', 1)


if __name__ == '__main__':
    unittest.main()
