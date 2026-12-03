"""Isolated fixture: echo targets bind only loopback, the proxy uses a temporary port."""
import asyncio, json, os, signal, socket, subprocess, sys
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
    root = Path(sys.argv[1]).resolve()
    binary = root / 'passgo'
    subprocess.run([str(binary), 'dev-cert', '--out-dir', str(root), '--name', 'localhost'], check=True, stdout=subprocess.DEVNULL)
    subprocess.run([str(binary), 'keygen', '--out-dir', str(root)], check=True, stdout=subprocess.DEVNULL)
    tcp = await asyncio.start_server(echo, '127.0.0.1', 0)
    udp, _ = await asyncio.get_running_loop().create_datagram_endpoint(Echo, local_addr=('127.0.0.1', 0))
    with socket.socket() as reserve:
        reserve.bind(('0.0.0.0', 0))
        port = reserve.getsockname()[1]
    config = f'''listen=["0.0.0.0:{port}"]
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
    (root/'ready.json').write_text(json.dumps({'port':port,'tcp':tcp.sockets[0].getsockname()[1],'udp':udp.get_extra_info('sockname')[1],'pid':os.getpid(),'server_pid':server.pid}))
    samples = []
    try:
        while not stop.is_set():
            status = Path(f'/proc/{server.pid}/status').read_text()
            memory = {line.split(':')[0]:line.split(':')[1].strip() for line in status.splitlines() if line.startswith(('VmRSS:','VmHWM:','Threads:'))}
            memory['cpu_ticks'] = Path(f'/proc/{server.pid}/stat').read_text().split()[13:15]
            samples.append(memory)
            try: await asyncio.wait_for(stop.wait(),1)
            except asyncio.TimeoutError: pass
    finally:
        tcp.close(); await tcp.wait_closed(); udp.close()
        server.terminate()
        try: server.wait(timeout=10)
        except subprocess.TimeoutExpired: server.kill(); server.wait()
        log.close()
        (root/'resources.json').write_text(json.dumps({'samples':samples,'clock_ticks_per_second':os.sysconf('SC_CLK_TCK')}))

if __name__=='__main__': asyncio.run(main())
