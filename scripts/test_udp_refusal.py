"""Run the real UDP error regression in a private network namespace, not the host."""
import json
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
if sys.platform != 'linux':
    raise SystemExit('UDP refusal namespace verification requires Linux')
build = subprocess.run(['cargo', 'test', '--locked', '-p', 'passgo-core', '--test',
    'resource_lifecycle', '--no-run', '--message-format=json'], cwd=ROOT,
    check=True, capture_output=True, text=True)
artifacts = [json.loads(line) for line in build.stdout.splitlines() if line.startswith('{')]
binary = next(item['executable'] for item in artifacts if item.get('reason') == 'compiler-artifact'
    and item.get('target', {}).get('name') == 'resource_lifecycle' and item.get('executable'))
assert Path(binary).resolve().is_relative_to(ROOT.resolve())
host_namespace = os.readlink('/proc/self/ns/net')
subprocess.run(['sudo', '-n', 'unshare', '--net', '--', 'bash',
    str(ROOT/'scripts/test_udp_refusal.sh'), binary, host_namespace],
    cwd=ROOT, check=True, timeout=120)
