"""Execute the real supervisor with isolated paths and mocked OS commands."""
import os
import hashlib
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
BASH = shutil.which('bash') or str(Path(shutil.which('git')).parent.parent / 'bin/bash.exe')

class StartupRollback(unittest.TestCase):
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
            script = (ROOT / 'platforms/openwrt/passgo-supervisor').read_text()
            script = script.replace('. /usr/share/libubox/jshn.sh', ':')
            script = script.replace('/etc/init.d/passgo reload', 'mock_reload')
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
                                    input=script, text=True, capture_output=True, env=env)
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertIn('previous configuration restored', (local / 'events').read_text())
            if confirmed:
                self.assertEqual((local / 'etc/config/passgo').read_text(), 'working-uci')
                self.assertEqual((local / 'etc/passgo/client.toml').read_text(), 'working-toml')
            else:
                self.assertTrue((local / 'disabled').is_file())

    def test_early_failure_restores_confirmed_pair(self):
        self.run_failure(True)

    def test_first_install_failure_disables_unconfirmed_capture(self):
        self.run_failure(False)

if __name__ == '__main__':
    unittest.main()

