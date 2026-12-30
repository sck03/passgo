"""Run the actual tuning state machine with an injected kernel; never invoke sysctl."""
import os
from pathlib import Path
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[1]


def main():
    base = ROOT / '.local/tests'
    base.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='vps-network-harness-', dir=base) as directory:
        local = Path(directory)
        harness = ROOT / 'scripts/vps/network-harness.rs'
        binary = local / ('network-tests.exe' if os.name == 'nt' else 'network-tests')
        subprocess.run(['rustc', '--edition=2024', '--crate-name', 'passgo_vps_network_harness',
                        '--test', str(harness), '-o', str(binary)],
                       cwd=ROOT, check=True, timeout=60)
        subprocess.run([str(binary), '--test-threads=1'], cwd=ROOT,
                       env=dict(os.environ, PASSGO_NETWORK_TEST_ROOT=str(local)),
                       check=True, timeout=60)


if __name__ == '__main__':
    main()
