"""Compare the retained CLI draft path with pure in-process presentation. No networking."""
import json
import os
import subprocess
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
EXE = ROOT / 'target/release' / ('passgo.exe' if os.name == 'nt' else 'passgo')
request = {'version': 1, 'action': {'type': 'draft', 'revision': 'absent', 'index': None, 'kind': 'route', 'document': {
    'name': 'fixture', 'action': 'proxy', 'match': {'all': [
        {'domain_suffix': ['example.invalid']}, {'not': {'port': [80]}}]}},
    'selection': [], 'edit': None}}

def main():
    samples = []
    data = json.dumps(request).encode()
    for _ in range(30):
        start = time.perf_counter_ns()
        result = subprocess.run([EXE, 'edit-profile', '--config', ROOT/'.local/tests/latency-absent.toml'],
            input=data, capture_output=True, cwd=ROOT, timeout=10, check=True)
        assert json.loads(result.stdout)['error'] is None
        samples.append(time.perf_counter_ns() - start)
    samples.sort()
    pure = json.loads((ROOT/'.local/reports/refactor-draft-latency.json').read_text())
    report = {'scope': 'local editor CPU and process launch only; not transport throughput', 'pure': pure,
        'cli': {'samples': len(samples), 'p50_ns': samples[15], 'p95_ns': samples[28], 'child_processes': 30}}
    (ROOT/'.local/reports/refactor-editor-comparison.json').write_text(json.dumps(report, indent=2))
    print(json.dumps(report))

if __name__ == '__main__':
    main()
