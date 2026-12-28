"""Exercise release binaries, SOCKS5, restricted IPC and independent GUI lifetime.
All fixtures are under the project. No system proxy, routing or DNS changes.
"""
import argparse, hashlib, json, os, socket, struct, subprocess, threading, time, uuid
from pathlib import Path
from gpui_smoke import verify as verify_native_ui
from process_metrics import sample

ROOT=Path(__file__).resolve().parents[1]
EXE=ROOT/'target/release/passgo.exe'
GUI=ROOT/'target/release/passgo-desktop.exe'

def port():
    with socket.socket() as s:s.bind(('127.0.0.1',0));return s.getsockname()[1]
def exact(s,n):
    data=b''
    while len(data)<n:
        chunk=s.recv(n-len(data))
        if not chunk:raise RuntimeError('unexpected EOF')
        data+=chunk
    return data
def main(visible_ui=False, debug=False, caption_mouse=False):
    global EXE, GUI
    if debug:
        EXE, GUI = ROOT/'target/debug/passgo.exe', ROOT/'target/debug/passgo-desktop.exe'
    folder=ROOT/'.local/smoke'/uuid.uuid4().hex[:12];folder.mkdir(parents=True)
    endpoint=r'\\.\pipe\passgo-test-'+folder.name
    env=os.environ.copy();env['TEMP']=str(ROOT/'.local/tmp');env['TMP']=env['TEMP']
    token=os.urandom(32);env['PASSGO_TEST_TOKEN']=token.hex()
    subprocess.run([EXE,'dev-cert','--out-dir',folder],cwd=ROOT,env=env,check=True,stdout=subprocess.DEVNULL)
    server_port,socks_port=port(),port()
    (folder/'server.toml').write_text(f'''listen=["127.0.0.1:{server_port}"]
certificate="server.pem"
private_key="server-key.pem"
upload_bytes_per_second=100000000
[[devices]]
id="smoke"
token_sha256="{hashlib.sha256(token).hexdigest()}"
[egress]
allow_private=["127.0.0.0/8"]
''')
    (folder/'client.toml').write_text(f'''listen=["127.0.0.1:{socks_port}"]
control='{endpoint}'
carriers=["h2"]
upload_bytes_per_second=100000000
[routing]
profile="proxy-all"
[[nodes]]
name="smoke"
host="127.0.0.1"
port={server_port}
server_name="localhost"
ca_file="server.pem"
token_env="PASSGO_TEST_TOKEN"
''')
    processes=[];logs=[]
    try:
        for role in ('server','client'):
            log=(folder/(role+'.log')).open('wb');logs.append(log)
            processes.append(subprocess.Popen([EXE,role,'--config',folder/(role+'.toml')],cwd=ROOT,env=env,stdout=log,stderr=log,creationflags=0x08000000))
        def control(*args):
            done=subprocess.run([EXE,'control','--endpoint',endpoint,*args],env=env,cwd=ROOT,capture_output=True,text=True,encoding='utf-8',timeout=8)
            if done.returncode:raise RuntimeError(done.stderr)
            return json.loads(done.stdout)
        for _ in range(30):
            try:before=control('status');break
            except Exception:time.sleep(.1)
        else:raise RuntimeError('core did not become ready')
        assert before['persistent_configuration']
        for _ in range(30):
            if before.get('network_monitor_active'):break
            time.sleep(.1);before=control('status')
        assert before['network_monitor_active']
        idle_before=sample(processes[1].pid);idle_started=time.monotonic()
        time.sleep(2)
        idle_after=sample(processes[1].pid)
        metrics={'idle_seconds':time.monotonic()-idle_started,'idle_before':idle_before,'idle_after':idle_after}
        listener=socket.socket();listener.bind(('127.0.0.1',0));listener.listen()
        target=listener.getsockname()
        accepted=[]
        def echo():
            peer,_=listener.accept();accepted.append(1)
            with peer:
                while b:=peer.recv(65536):peer.sendall(b)
            listener.close()
        thread=threading.Thread(target=echo,daemon=True);thread.start()
        with socket.create_connection(('127.0.0.1',socks_port),timeout=5) as stream:
            stream.sendall(b'\x05\x01\x00');assert exact(stream,2)==b'\x05\x00'
            stream.sendall(b'\x05\x01\x00\x01'+socket.inet_aton(target[0])+struct.pack('!H',target[1]))
            reply=exact(stream,4);assert reply[1]==0
            exact(stream,6 if reply[3]==1 else 18)
            payload=os.urandom(8192);stream.sendall(payload);assert exact(stream,len(payload))==payload
            def traffic_burst():
                stream.sendall(payload)
                assert exact(stream, len(payload)) == payload
            visual=verify_native_ui(GUI, ROOT, env, endpoint, control, traffic_burst if visible_ui else None, mouse=caption_mouse)
            metrics['load_before']=sample(processes[1].pid);load_started=time.monotonic()
            round_trips=[]
            for _ in range(32):
                started=time.perf_counter_ns();stream.sendall(payload);assert exact(stream,len(payload))==payload
                round_trips.append(time.perf_counter_ns()-started)
            metrics['load_seconds']=time.monotonic()-load_started;metrics['load_after']=sample(processes[1].pid)
            round_trips.sort();metrics.update({'round_trip_samples':32,'payload_bytes_each':len(payload),'round_trip_p50_ns':round_trips[16],'round_trip_p95_ns':round_trips[30]})
            snapshot=control('status');assert snapshot['instance']==before['instance'];assert len(snapshot['flows'])==1
            control('select','quota','--strategy','manual')
            current=control('status');assert current['protocol_order'][0]=='quota';assert current['flows'][0]['protocol']=='Anchor'
            limited=control('limit','2500000');assert limited['upload_bytes_per_second']==2500000
            assert limited['upload_bytes']>=current['upload_bytes'];assert limited['instance']==before['instance']
            assert control('family','ipv4-only')['node_family']=='ipv4-only'
            assert control('select-node','smoke')['nodes'][0]=='smoke'
            assert control('adaptive','true')['adaptive_upload']
            previous_network=control('status')['network_generation']
            network=control('network-changed');assert network['network_generation']>previous_network
            stream.sendall(payload);assert exact(stream,len(payload))==payload
            stream.shutdown(socket.SHUT_WR);assert stream.recv(1)==b''
        thread.join(timeout=3);assert accepted==[1]
        stopped=control('stop');assert not stopped['running'];assert control('start')['running']
        processes[1].terminate();processes[1].wait(timeout=5)
        log=(folder/'client-restart.log').open('wb');logs.append(log)
        processes[1]=subprocess.Popen([EXE,'client','--config',folder/'client.toml'],cwd=ROOT,env=env,stdout=log,stderr=log,creationflags=0x08000000)
        for _ in range(30):
            try:
                restored=control('status')
                if restored['instance']!=before['instance']:break
            except Exception:pass
            time.sleep(.1)
        else:raise RuntimeError('restarted core did not become ready')
        assert restored['node_family']=='ipv4-only';assert restored['upload_bytes_per_second']==2500000
        assert restored['protocol_order'][0]=='quota';assert restored['adaptive_upload']
        report={'passed':True,'checks':['SOCKS5/TCP echo','local IPC owner access','GUI process exits while original TCP remains','configuration generation and new-flow-only selection','shared live upload limit without resetting charged bytes','network change preserves established TCP','persistent family/protocol/rate/adaptive settings survive daemon restart','stop/start'],'project_local_fixtures':True}
        report['resources']=metrics
        report['network_monitor_active']=before['network_monitor_active']
        report['native_ui']=visual
        if visual:report['visible_ui']=visual
        (folder/'report.json').write_text(json.dumps(report,indent=2));print(json.dumps(report))
    finally:
        for p in processes:
            p.terminate()
            try:p.wait(timeout=5)
            except subprocess.TimeoutExpired:p.kill();p.wait()
        for log in logs:log.close()

if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--visible-ui',action='store_true',help='run pixel checks on an isolated interactive Windows desktop')
    parser.add_argument('--debug',action='store_true',help='verify the current development binaries')
    parser.add_argument('--caption-mouse',action='store_true',help='click window controls using real input on an isolated Windows desktop')
    args = parser.parse_args()
    main(args.visible_ui, args.debug, args.caption_mouse)
