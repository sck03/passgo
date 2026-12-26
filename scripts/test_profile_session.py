"""Exercise the actual offline CLI session, including save-as paging and bounded EOF."""
import argparse
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[1]


def encoded(action):
    return json.dumps({'version': 1, 'action': action}, separators=(',', ':')).encode()


def pages(call, first):
    view = first['profile']
    while len(view['fields']) < view['total']:
        page = call({'type': 'inspect_page', 'revision': view['revision'], 'offset': len(view['fields'])})['profile']
        assert page['revision'] == view['revision'] and page['offset'] == len(view['fields']) and page['fields']
        view['fields'].extend(page['fields'])
    return view


def run(exe):
    parent = ROOT / '.local/tests'
    parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='profile-session-', dir=parent) as directory:
        folder = Path(directory).resolve()
        assert folder.is_relative_to(parent.resolve()) and not folder.is_symlink()
        source = folder / 'source.toml'
        document = "listen=['127.0.0.1:0']\n" + ''.join(
            f"[[nodes]]\nname='fixture-{i}'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken_env='FIXTURE_TOKEN'\n"
            for i in range(12))
        source.write_text(document, encoding='utf-8')
        original = hashlib.sha256(source.read_bytes()).hexdigest()
        command = [str(exe), 'edit-profile', '--config', str(source)]
        count = 0

        def one(action):
            nonlocal count
            count += 1
            reply = subprocess.run(command, input=encoded(action), capture_output=True, timeout=10, check=True)
            result = json.loads(reply.stdout)
            assert not result.get('error'), result.get('error')
            return result

        started = time.perf_counter()
        expected = pages(one, one({'type': 'inspect'}))
        separate_ms = (time.perf_counter() - started) * 1000
        proc = subprocess.Popen(command + ['--session'], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        watchdog = threading.Timer(30, proc.kill)
        watchdog.start()
        requests = 0

        def call(action):
            nonlocal requests
            requests += 1
            data = encoded(action)
            proc.stdin.write(struct.pack('!I', len(data)) + data)
            proc.stdin.flush()
            header = proc.stdout.read(4)
            assert len(header) == 4, 'truncated response header'
            size, = struct.unpack('!I', header)
            assert 0 < size <= 65536
            data = proc.stdout.read(size)
            assert len(data) == size, 'truncated response'
            reply = json.loads(data)
            assert reply['version'] == 1 and not reply.get('error'), reply.get('error')
            return reply

        try:
            started = time.perf_counter()
            actual = pages(call, call({'type': 'inspect'}))
            session_ms = (time.perf_counter() - started) * 1000
            assert actual == expected
            output = folder / 'saved.toml'
            saved = pages(call, call({'type': 'save', 'revision': actual['revision'],
                'values': {'resources.buffer_bytes': '8388608'}, 'output': str(output)}))
            assert output.exists() and any(f['key'] == 'resources.buffer_bytes' and f['value'] == '8388608' for f in saved['fields'])
            assert hashlib.sha256(source.read_bytes()).hexdigest() == original
            proc.stdin.close()
            assert proc.wait(timeout=5) == 0
        finally:
            watchdog.cancel()
            if proc.poll() is None:
                proc.kill()
            proc.wait(timeout=5)
            proc.stdout.close()
        for wire in [struct.pack('!I', 65537), struct.pack('!I', 4) + b'{']:
            invalid = subprocess.run(command + ['--session'], input=wire, capture_output=True, timeout=5)
            assert invalid.returncode != 0 and not invalid.stdout
        return {'passed': True, 'fields': len(expected['fields']), 'one_shot_processes': count,
            'session_processes': 1, 'requests_including_save_as': requests,
            'one_shot_ms': round(separate_ms, 3), 'session_ms': round(session_ms, 3),
            'scope': 'single local sample; equivalent profile views, save-as paging, source preserved, oversized/truncated frames'}


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--exe', type=Path, default=ROOT / 'dist/windows/passgo.exe')
    parser.add_argument('--output', type=Path)
    args = parser.parse_args()
    result = json.dumps(run(args.exe.resolve()), ensure_ascii=False, indent=2)
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(result + '\n', encoding='utf-8')
    print(result)
