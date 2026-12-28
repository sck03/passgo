"""Run authenticated Linux H2/H3 echoes inside the isolated VPS fixture directory."""
import json
import os
from pathlib import Path
import subprocess
import sys


def main():
    root = Path(sys.argv[1]).resolve()
    ready = json.loads((root / 'ready.json').read_text())
    config = root / 'loopback-client.toml'
    config.write_text(f'''listen=["127.0.0.1:0"]
upload_bytes_per_second=100000000
[[nodes]]
name="remote-loopback"
host="127.0.0.1"
port={ready['port']}
server_name="localhost"
ca_file="server.pem"
token_env="PASSGO_LOOPBACK_TOKEN"
[[rules]]
name="owned-echo"
action="proxy"
cidrs=["127.0.0.0/8","::1/128"]
''')
    env = os.environ.copy()
    env['PASSGO_LOOPBACK_TOKEN'] = (root / 'device-token.hex').read_text().strip()
    env['TMPDIR'] = str(root)
    results = []
    protocols = sys.argv[2:]
    if not protocols:
        raise ValueError("Missing protocol catalog")
    cases = ((protocol, carrier, udp) for protocol in protocols
             for carrier in ('h2', 'h3') for udp in (False, True))
    for protocol, carrier, udp in cases:
        name = f'{protocol}-{carrier}-{"udp" if udp else "tcp"}'
        args = [str(root / 'passgo'), 'bench', '--config', str(config),
                '--target', f'127.0.0.1:{ready["udp" if udp else "tcp"]}',
                '--protocol', protocol, '--carrier', carrier,
                '--bytes', str(4096 if udp else 65536)]
        if udp:
            args.append('--udp')
        try:
            done = subprocess.run(args, env=env, cwd=root, capture_output=True,
                                  text=True, encoding='utf-8', timeout=30)
            result = {'case': name, 'exit_code': done.returncode}
            if done.returncode == 0:
                result['measurement'] = json.loads(done.stdout)
            else:
                result['error'] = done.stderr.strip()
        except subprocess.TimeoutExpired:
            result = {'case': name, 'error': 'test timeout'}
        results.append(result)
    report = {'schema': 1, 'path': 'VPS loopback', 'tests': results}
    (root / 'loopback-results.json').write_text(json.dumps(report, indent=2))
    print(json.dumps(report))


if __name__ == '__main__':
    main()
