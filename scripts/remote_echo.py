"""Isolated fixture: echo targets bind only loopback, the proxy uses a temporary port."""
import argparse, asyncio, collections, json, os, signal, socket, subprocess, sys, time
from pathlib import Path

async def echo(reader, writer):
    try:
        while data := await reader.read(65536):
            writer.write(data)
            await writer.drain()
    finally:
        writer.close()
        await writer.wait_closed()

class Echo(asyncio.DatagramProtocol):
    def connection_made(self, transport):
        self.transport = transport
    def datagram_received(self, data, peer):
        self.transport.sendto(data, peer)

async def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser()
    parser.add_argument('directory', type=Path)
    parser.add_argument('--seconds', type=int, default=1800)
    args = parser.parse_args()
    if not 1 <= args.seconds <= 172800:
        raise ValueError('fixture duration must be 1..172800 seconds')
    root = args.directory.resolve()
    binary = root / 'passgo'
    subprocess.run([str(binary), 'dev-cert', '--out-dir', str(root), '--name', 'localhost'], check=True, stdout=subprocess.DEVNULL)
    subprocess.run([str(binary), 'keygen', '--out-dir', str(root)], check=True, stdout=subprocess.DEVNULL)
    tcp = await asyncio.start_server(echo, '127.0.0.1', 0)
    udp, _ = await asyncio.get_running_loop().create_datagram_endpoint(Echo, local_addr=('127.0.0.1', 0))
    tcp6 = await asyncio.start_server(echo, '::1', 0)
    udp6, _ = await asyncio.get_running_loop().create_datagram_endpoint(Echo, local_addr=('::1', 0))
    with socket.socket() as reserve:
        reserve.bind(('0.0.0.0', 0))
        port = reserve.getsockname()[1]
    config = f'''listen=["0.0.0.0:{port}","[::]:{port}"]
certificate="server.pem"
private_key="server-key.pem"
upload_bytes_per_second=100000000
''' + (root/'device.toml').read_text() + '\n[egress]\nallow_private=["127.0.0.0/8","::1/128"]\n'
    (root/'server.toml').write_text(config)
    log = (root/'server.log').open('wb')
    server = subprocess.Popen([str(binary),'server','--config',str(root/'server.toml')], stdout=log, stderr=subprocess.STDOUT)
    stop = asyncio.Event()
    for sig in (signal.SIGINT, signal.SIGTERM):
        asyncio.get_running_loop().add_signal_handler(sig, stop.set)
    await asyncio.sleep(0.5)
    if server.poll() is not None:
        raise RuntimeError('server failed to start')
    (root/'ready.json').write_text(json.dumps({'port':port,'tcp':tcp.sockets[0].getsockname()[1],'udp':udp.get_extra_info('sockname')[1], 'tcp6':tcp6.sockets[0].getsockname()[1], 'udp6':udp6.get_extra_info('sockname')[1], 'pid':os.getpid(),'server_pid':server.pid}))
    samples = collections.deque(maxlen=3600)
    count = 0
    deadline = time.monotonic() + args.seconds
    resource_log = (root/'resources.jsonl').open('w')
    try:
        while not stop.is_set() and time.monotonic() < deadline:
            status = Path(f'/proc/{server.pid}/status').read_text()
            memory = {line.split(':')[0]:line.split(':')[1].strip() for line in status.splitlines() if line.startswith(('VmRSS:','VmHWM:','Threads:'))}
            memory['cpu_ticks'] = Path(f'/proc/{server.pid}/stat').read_text().split()[13:15]
            memory['monotonic_seconds'] = time.monotonic()
            samples.append(memory)
            count += 1
            resource_log.write(json.dumps(memory)+'\n'); resource_log.flush()
            try: await asyncio.wait_for(stop.wait(),1)
            except asyncio.TimeoutError: pass
    finally:
        tcp.close(); await tcp.wait_closed(); udp.close()
        tcp6.close(); await tcp6.wait_closed(); udp6.close()
        server.terminate()
        try: server.wait(timeout=10)
        except subprocess.TimeoutExpired: server.kill(); server.wait()
        log.close()
        resource_log.close()
        (root/'resources.json').write_text(json.dumps({'samples':list(samples),'total_samples':count,'clock_ticks_per_second':os.sysconf('SC_CLK_TCK')}))

if __name__=='__main__': asyncio.run(main())
