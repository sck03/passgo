"""Owned loopback fixtures for release matrix and sustained business validation."""
import argparse
import asyncio
import hashlib
import json
import os
from pathlib import Path
import subprocess
import time
import uuid
from protocol_catalog import PROTOCOLS
from process_metrics import sample as process_sample

ROOT = Path(__file__).resolve().parents[1]


class Echo(asyncio.DatagramProtocol):
    def connection_made(self, transport):
        self.transport = transport

    def datagram_received(self, data, peer):
        self.transport.sendto(data, peer)


async def tcp_echo(reader, writer):
    try:
        while data := await asyncio.wait_for(reader.read(65536), 140):
            writer.write(data)
            await asyncio.wait_for(writer.drain(), 140)
    except (ConnectionError, asyncio.TimeoutError):
        pass
    finally:
        writer.close()
        try:
            await writer.wait_closed()
        except ConnectionError:
            pass


async def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--core', type=Path, default=ROOT / ('target/release/passgo.exe' if os.name == 'nt' else 'target/release/passgo'))
    parser.add_argument('--client-core', type=Path, help='Full client test program when --core is a VPS-only build')
    parser.add_argument('--seconds', type=int, default=60)
    parser.add_argument('--rounds', type=int, default=1)
    parser.add_argument('--rss-limit-mib', type=int, default=256)
    args = parser.parse_args()
    if not 1 <= args.seconds <= 604800 or not 1 <= args.rounds <= 100:
        parser.error('seconds must be 1..604800 and rounds 1..100')
    if not 64 <= args.rss_limit_mib <= 65536:
        parser.error('rss-limit-mib must be 64..65536 per process')
    core = args.core.resolve(strict=True)
    client_core = args.client_core.resolve(strict=True) if args.client_core else core
    os.umask(0o077)
    folder = ROOT / '.local/reports' / ('loopback-' + uuid.uuid4().hex[:12])
    folder.mkdir(parents=True)
    env = os.environ.copy()
    env['PASSGO_TEST_TOKEN'] = os.urandom(32).hex()
    env['TEMP'] = env['TMP'] = env['TMPDIR'] = str(ROOT / '.local/tmp')
    Path(env['TMPDIR']).mkdir(parents=True, exist_ok=True)
    children, peers, transports = [], [], []
    flags = {'creationflags': subprocess.CREATE_NO_WINDOW} if os.name == 'nt' else {}

    async def spawn(*command):
        executable = client_core if command and command[0] in ('bench', 'soak') else core
        process = await asyncio.create_subprocess_exec(str(executable), *map(str, command), cwd=ROOT, env=env,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE, **flags)
        children.append(process)
        return process

    async def run(*command, timeout=150):
        process = await spawn(*command)
        try:
            out, err = await asyncio.wait_for(process.communicate(), timeout)
        except asyncio.TimeoutError:
            process.kill()
            await process.wait()
            return {'exit_code': -1, 'error': 'TIMEOUT'}
        finally:
            if process.returncode is not None:
                children.remove(process)
        return {'exit_code': process.returncode, 'stdout': out.decode('utf-8', 'replace'),
                'stderr': err.decode('utf-8', 'replace')}

    report = {'schema': 1, 'scope': 'local loopback only',
              'binary_sha256': hashlib.sha256(core.read_bytes()).hexdigest(),
              'client_binary_sha256': hashlib.sha256(client_core.read_bytes()).hexdigest(),
              'requested_soak_seconds': args.seconds, 'matrix': [],
              'rss_limit_bytes_per_process': args.rss_limit_mib * 1048576,
              'max_sampled_rss_bytes': 0, 'resource_samples': 0, 'resource_limit_exceeded': False,
              'public_ipv6_verified': False, 'performance_comparison_verified': False}
    started = time.monotonic()
    stop_monitor = asyncio.Event()
    async def monitor():
        with (folder / 'resources.jsonl').open('w', encoding='utf-8') as log:
            while not stop_monitor.is_set():
                for process in tuple(children):
                    if process.returncode is not None:
                        continue
                    value = process_sample(process.pid)
                    if value:
                        value['elapsed_seconds'] = time.monotonic() - started
                        report['max_sampled_rss_bytes'] = max(report['max_sampled_rss_bytes'], value['rss_bytes'])
                        report['resource_samples'] += 1
                        if value['rss_bytes'] > report['rss_limit_bytes_per_process']:
                            report['resource_limit_exceeded'] = True
                        log.write(json.dumps(value) + chr(10))
                log.flush()
                try:
                    await asyncio.wait_for(stop_monitor.wait(), 5)
                except asyncio.TimeoutError:
                    pass
    async def server_log(reader):
        total = 0
        with (folder / 'server.log').open('wb') as output:
            while chunk := await reader.read(4096):
                remaining = max(0, 8 * 1048576 - total)
                output.write(chunk[:remaining])
                total += len(chunk)
        report['server_log_truncated'] = total > 8 * 1048576
    monitoring = asyncio.create_task(monitor())
    stderr_task = None
    active_tcp = set()
    report['peak_target_tcp_connections'] = 0
    async def tracked_echo(reader, writer):
        active_tcp.add(writer)
        report['peak_target_tcp_connections'] = max(report['peak_target_tcp_connections'], len(active_tcp))
        try:
            await tcp_echo(reader, writer)
        finally:
            active_tcp.discard(writer)
    try:
        result = await run('dev-cert', '--out-dir', folder)
        if result['exit_code']:
            raise RuntimeError('certificate fixture failed')
        server_config = folder / 'server.toml'
        server_config.write_text('listen=["127.0.0.1:0","[::1]:0"]\ncertificate="server.pem"\nprivate_key="server-key.pem"\nupload_bytes_per_second=100000000\n'
            + '[[devices]]\nid="loopback"\ntoken_sha256="' + hashlib.sha256(bytes.fromhex(env['PASSGO_TEST_TOKEN'])).hexdigest()
            + '"\n[egress]\nallow_private=["127.0.0.0/8","::1/128"]\n', encoding='utf-8')
        server = await spawn('server', '--config', server_config)
        addresses = []
        for _ in range(2):
            line = await asyncio.wait_for(server.stdout.readline(), 15)
            if not line.startswith(b'TLS H2/TCP + H3/UDP '):
                raise RuntimeError('proxy did not become ready')
            addresses.append(line.decode().split()[-1])
        stderr_task = asyncio.create_task(server_log(server.stderr))
        targets = []
        for host in ('127.0.0.1', '::1'):
            tcp = await asyncio.start_server(tracked_echo, host, 0)
            udp, _ = await asyncio.get_running_loop().create_datagram_endpoint(Echo, local_addr=(host, 0))
            peers.append(tcp)
            transports.append(udp)
            prefix = '[' + host + ']' if ':' in host else host
            targets.append((prefix + ':' + str(tcp.sockets[0].getsockname()[1]), prefix + ':' + str(udp.get_extra_info('sockname')[1])))
        configs = []
        for i, address in enumerate(addresses):
            host, port = address.rsplit(':', 1)
            host = host.strip('[]')
            config = folder / f'client-{i}.toml'
            config.write_text('listen=["127.0.0.1:0"]\nupload_bytes_per_second=100000000\nnode_strategy="manual"\n[routing]\nprofile="proxy-all"\n'
                + f'[[nodes]]\nname="loopback"\nhost="{host}"\nport={port}\nserver_name="localhost"\nca_file="server.pem"\ntoken_env="PASSGO_TEST_TOKEN"\n', encoding='utf-8')
            configs.append(config)
        # Shuffle a fixed seed for reproducible order; retain every failed sample.
        import random
        cases = [(i, j, protocol, carrier, udp) for i in range(2) for j in range(2)
                 for protocol in PROTOCOLS for carrier in ('h2', 'h3') for udp in (False, True)]
        rng = random.Random(20261203)
        for round_number in range(args.rounds):
            rng.shuffle(cases)
            for i, j, protocol, carrier, udp in cases:
                command = ['bench', '--config', configs[i], '--target', targets[j][int(udp)],
                           '--protocol', protocol, '--carrier', carrier, '--bytes', str(2048 if udp else 65536)]
                if udp:
                    command.append('--udp')
                result = await run(*command)
                row = {'round': round_number + 1, 'inbound': 4 if i == 0 else 6,
                       'outbound': 4 if j == 0 else 6, 'protocol': protocol, 'carrier': carrier, 'udp': udp,
                       'passed': result['exit_code'] == 0}
                if row['passed']:
                    row['measurement'] = json.loads(result['stdout'])
                    samples = row['measurement'].get('samples', [])
                    mode = ('native-dgram' if carrier == 'h3' else 'stream-dgram') if udp else 'stream'
                    expected = (protocol, carrier, mode, 'IPv4' if i == 0 else 'IPv6')
                    def verified(sample):
                        path = sample.get('path') or {}
                        return (path.get('protocol', '').lower(), path.get('carrier', '').lower(),
                                path.get('mode'), path.get('node_family')) == expected
                    if not samples or not all(verified(sample) for sample in samples):
                        row.update(passed=False, error='UNVERIFIED_PATH')
                else:
                    row['error'] = result
                report['matrix'].append(row)
                (folder / 'results.json').write_text(json.dumps(report, indent=2), encoding='utf-8')
        result = await run('soak', '--config', configs[0], '--tcp-target', targets[1][0],
                           '--udp-target', targets[1][1], '--seconds', args.seconds,
                           '--output', folder / 'soak.jsonl', timeout=args.seconds + 300)
        report['soak'] = result
        drain_until = time.monotonic() + 3
        while active_tcp and time.monotonic() < drain_until:
            await asyncio.sleep(.05)
        report['target_tcp_connections_after_drain'] = len(active_tcp)
        report['completed'] = (result['exit_code'] == 0 and all(r['passed'] for r in report['matrix'])
                               and report['resource_samples'] > 0 and not report['resource_limit_exceeded'] and not active_tcp)
        report['local_business_24h_completed'] = args.seconds >= 86400 and report['completed']
        report['release_24h_acceptance_completed'] = False
        report['unverified'] = ['physical network recovery', 'platform power/background lifecycle',
                                'WAN PMTU and switching', 'long-term resource slope review']
        server.terminate()
        await asyncio.wait_for(server.wait(), 10)
        await stderr_task
        children.remove(server)
    finally:
        stop_monitor.set()
        await monitoring
        for process in children:
            if process.returncode is None:
                process.kill()
            await process.wait()
        if stderr_task:
            await stderr_task
        for peer in peers:
            peer.close()
            await peer.wait_closed()
        for transport in transports:
            transport.close()
        report['elapsed_seconds'] = time.monotonic() - started
        (folder / 'results.json').write_text(json.dumps(report, indent=2), encoding='utf-8')
        print(json.dumps({'report': str(folder / 'results.json'), 'completed': report.get('completed', False)}))
    if not report.get('completed'):
        raise SystemExit(1)


if __name__ == '__main__':
    asyncio.run(main())
