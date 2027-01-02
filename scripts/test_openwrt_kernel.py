"""Actual C/Rust/nft/Health/recovery chain in a disposable Linux network namespace."""
import argparse,json,os,pathlib,re,shlex,socket,subprocess,sys,tempfile,threading,time
ROOT=pathlib.Path(__file__).resolve().parents[1]
CONTROL_VERSION = 4
def call(*args,timeout=15):
    result=subprocess.run(args,capture_output=True,text=True,timeout=timeout)
    if result.returncode:raise RuntimeError('fixture command failed: '+result.stderr[:2048])
    return result.stdout
def ifindex(name):return json.loads(call('ip','-j','link','show','dev',name))[0]['ifindex']

def ingress_bindings(core, state, owner):
    """Real namespace link identities and nft compiler, deterministic netifd replies."""
    root=state/'netifd'
    root.mkdir()
    tool=root/'ubus'
    tool.write_text('#!/bin/sh\ncase "$*" in\n'
                    '  *"network.interface dump") cat "$TEST_NETIFD" ;;\n'
                    '''  *"uci get"*) printf '%s\\n' '{"values":{"zone":{".type":"zone","name":"lan","network":["lan"]}}}' ;;\n'''
                    '  *) exit 2 ;;\nesac\n')
    tool.chmod(0o700)
    inventory=root/'net.json'
    def report(device):
        inventory.write_text(json.dumps({'interface':[
            {'interface':'lan','up':True,'device':'pglan'},
            {'interface':'guest','up':True,'l3_device':device,'device':'pglan'},
            {'interface':'other','up':True,'l3_device':device}]}))
    env=dict(os.environ,PATH=str(root)+':'+os.environ['PATH'],TEST_NETIFD=str(inventory))
    def execute(*args, success=True):
        result=subprocess.run([str(core),*args],env=env,capture_output=True,text=True,timeout=10)
        assert (result.returncode==0)==success,(args,result.stderr)
        return result.stdout
    (root/'network.json').write_text(json.dumps({'name':'pgtest','control':'/var/run/passgo/control.sock',
        'dns4':'198.19.255.2','dns6':'fd00::2'}))
    (root/'tun').write_text('pgtest\n')
    raw=['pgvlan.'+str(i) for i in range(10)]
    def plan(selectors):
        (root/'settings.json').write_text(json.dumps({'values':{'main':{'scope':'all','interfaces':selectors}}}))
        return json.loads(execute('router-plan','--network',str(root/'network.json'),'--settings',
            str(root/'settings.json'),'--resolve','--owner',owner))
    report('pgdelay')
    assert plan([])['interfaces']==['pglan']
    for name in raw:
        call('ip','link','add',name,'type','dummy')
        call('ip','link','set',name,'up')
    selectors=['@lan','@guest','@other',*raw]
    pending=plan(selectors)
    assert sorted(pending['waiting'])==['@guest','@other'] and 'nft' not in pending and 'blocked_nft' not in pending
    call('ip','link','add','pgdelay','type','dummy')
    assert 'nft' not in plan(selectors)
    call('ip','link','set','pgdelay','up')
    ready=plan(selectors)
    assert ready['interfaces']==sorted(['pgdelay','pglan',*raw])
    for key in ['nft','blocked_nft']:
        subprocess.run(['nft','-c','-f','-'],input=ready[key],text=True,check=True,capture_output=True,timeout=8)
    def bind():
        (root/'links').write_text(''.join(f'{name} {ifindex(name)}\n' for name in ['pgtest',*ready['interfaces']]))
    bind()
    check=['openwrt','check-interfaces','--state',str(root)]
    execute(*check)
    report(raw[0])
    execute(*check,success=False)
    report('pgdelay')
    execute(*check)
    call('ip','link','del','pgdelay')
    call('ip','link','add','pgdelay','type','dummy')
    call('ip','link','set','pgdelay','up')
    execute(*check,success=False)
    bind()
    execute(*check)
    print('Twelve ingress devices, delayed link, aliases, remap, changed ifindex and both nft plans passed',flush=True)

def mock_health(endpoint,hang):
    listener=socket.socket(socket.AF_UNIX);listener.bind(endpoint);listener.listen(8)
    while True:
        peer,_=listener.accept()
        if pathlib.Path(hang).exists():time.sleep(10);peer.close();continue
        with peer:
            data=b''
            while b'\n'not in data and len(data)<=65536:
                chunk=peer.recv(4096)
                if not chunk:break
                data+=chunk
            request=json.loads(data)
            if request!={'version':CONTROL_VERSION,'command':{'type':'health'}}:raise RuntimeError('unexpected Health request')
            response={'version':CONTROL_VERSION,'error':None,'health':{'instance':'a'*32,'generation':1,
                'sequence':1,'network_generation':1,'running':True,'active_flows':0,
                'application_upload_bytes':0,'application_download_bytes':0,
                'application_upload_rate':None,'application_download_rate':None}}
            peer.sendall(json.dumps(response).encode()+b'\n')
def main():
    parser=argparse.ArgumentParser();parser.add_argument('--core',type=pathlib.Path);parser.add_argument('--collector',type=pathlib.Path);parser.add_argument('--compiler-library',type=pathlib.Path);parser.add_argument('--inside',action='store_true');parser.add_argument('--mock',nargs=2);args=parser.parse_args()
    if args.mock:return mock_health(*args.mock)
    if sys.platform!='linux':print('Skipped: actual kernel namespace requires Linux');return
    paths=[args.core,args.collector,args.compiler_library]
    if not all(path and path.is_file()for path in paths):raise RuntimeError('core/collector/compiler-library must be real built files')
    if not args.inside:
        # A private sysfs mount is required to observe this namespace's links.
        prefix=[] if os.geteuid()==0 else ['sudo','-n']
        prefix+=['unshare','-mn','--propagation','private','sh','-ec',
                 'mount -t sysfs sysfs /sys; exec "$@"','private-sysfs']
        subprocess.run([*prefix,sys.executable,str(pathlib.Path(__file__).resolve()),'--inside','--core',str(args.core.resolve()),'--collector',str(args.collector.resolve()),'--compiler-library',str(args.compiler_library.resolve())],check=True,timeout=180);return
    if any(os.readlink('/proc/self/ns/'+kind)==os.readlink('/proc/1/ns/'+kind) for kind in ('net','mnt')):
        raise RuntimeError('refusing tests outside the disposable namespaces')
    call('ip','link','set','lo','up')
    for name in ['pgtest','pglan']:call('ip','link','add',name,'type','dummy');call('ip','link','set',name,'up')
    subprocess.run(['nft','-f','-'],input='table inet fw4 {\n chain forward {\n type filter hook forward priority 0; policy accept;\n counter comment "foreign-kept"\n }\n}\n',text=True,check=True,capture_output=True)
    base=ROOT/'.local/tests';base.mkdir(parents=True,exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='native-network-',dir=base)as directory:
        state=pathlib.Path(directory);owner='passgo-'+'1'*32;endpoint=str(state/'control.sock');hang=state/'hang'
        ingress_bindings(args.core,state,owner)
        core=subprocess.Popen([sys.executable,str(pathlib.Path(__file__).resolve()),'--mock',endpoint,str(hang)],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        monitors=[]
        try:
            for _ in range(100):
                if pathlib.Path(endpoint).exists():break
                time.sleep(.03)
            else:raise RuntimeError('mock Health did not listen')
            birth=pathlib.Path('/proc/'+str(core.pid)+'/stat').read_text().rsplit(')',1)[1].split()[19]
            capture=f'''table inet passgo_capture {{
 comment "{owner}"
 counter pg_direct4 {{ }}
 set direct4 {{
 type ipv4_addr; flags interval;
 elements = {{ 192.0.2.0/24, 198.51.100.0/24 }}
 }}
 chain ingress {{
 type filter hook prerouting priority -140; policy accept;
 iifname {{ "pglan", "pgtest" }} jump selected
 }}
 chain selected {{
 ip daddr @direct4 counter name pg_direct4 return
 meta l4proto {{ tcp, udp }} th dport 53 return
 meta mark set (meta mark & 0x00ffffff) | 0x39000000
 }}
}}
insert rule inet fw4 forward meta mark & 0xff000000 == 0x39000000 oifname "pgtest" accept comment "{owner}"
insert rule inet fw4 forward iifname "pgtest" ct state established,related accept comment "{owner}"
'''
            (state/'owner').write_text(owner);(state/'tun').write_text('pgtest');(state/'failure').write_text('bypass');(state/'phase').write_text('active')
            links=[]
            for name in ['pgtest','pglan']:links.append(name+' '+str(ifindex(name)))
            (state/'links').write_text('\n'.join(links)+'\n');(state/'child').write_text(str(core.pid)+' '+birth+'\n')
            definitions=(ROOT/'platforms/openwrt/passgo-supervisor').read_text().split('case "${1:-}" in',1)[0].replace('. /usr/share/libubox/jshn.sh',':')
            definitions=definitions.replace('/usr/libexec/passgo-log-cron remove',':')
            (state/'active.nft').write_text(capture[:capture.index('insert rule')])
            batch=subprocess.run(['sh','-s'],input=definitions+'\ntag='+shlex.quote(owner)+'\ncapture_batch '+shlex.quote(str(state/'active.nft'))+'\n',text=True,check=True,capture_output=True).stdout
            capture=batch+capture[capture.index('insert rule'):]
            (state/'install.nft').write_text(capture)
            call(str(args.core),'openwrt','specification','--state',str(state),'--compiler-library',str(args.compiler_library),timeout=15)
            assert 'passgo_capture'not in call('nft','list','tables'),'compiler dryrun mutated kernel'
            # A table appearing after capture_batch checked absence must remain untouched.
            subprocess.run(['nft','-f','-'],input='create table inet passgo_capture { comment "foreign-capture-kept"; }\n',text=True,check=True,capture_output=True)
            foreign=call('nft','-s','list','ruleset')
            collision=subprocess.run(['nft','-f',str(state/'install.nft')],capture_output=True,timeout=8)
            assert collision.returncode!=0,'exclusive capture creation merged a foreign table'
            assert call('nft','-s','list','ruleset')==foreign,'failed capture changed foreign policy'
            call('nft','delete','table','inet','passgo_capture')
            subprocess.run(['nft','-f',str(state/'install.nft')],check=True,capture_output=True)
            for family in ['-4','-6']:
                call('ip',family,'route','add','table','20391','default','dev','pgtest','proto','242')
                call('ip',family,'rule','add','priority','12010','fwmark','0x39000000/0xff000000','lookup','20391','protocol','242')
            verify=[str(args.core),'openwrt','verify','--state',str(state),'--collector',str(args.collector)]
            monitor=[str(args.core),'openwrt','monitor','--state',str(state),'--collector',str(args.collector),'--core',str(pathlib.Path(sys.executable).resolve()),'--endpoint',endpoint]
            call(*verify)
            # Unplanned capture policy and changed interval membership are detected.
            call('nft','add','rule','inet','passgo_capture','selected','drop')
            changed=subprocess.run(verify,capture_output=True,timeout=8);assert changed.returncode!=0
            call('nft','delete','table','inet','passgo_capture')
            subprocess.run(['nft','-f','-'],input=capture[:capture.index('insert rule')],text=True,check=True,capture_output=True)
            call(*verify)
            call('nft','add','element','inet','passgo_capture','direct4','{','203.0.113.0/24','}')
            changed=subprocess.run(verify,capture_output=True,timeout=8);assert changed.returncode!=0
            call('nft','delete','table','inet','passgo_capture')
            subprocess.run(['nft','-f','-'],input=capture[:capture.index('insert rule')],text=True,check=True,capture_output=True)
            call(*verify)
            # A missing policy route is not accepted from the other address family.
            call('ip','-6','route','del','table','20391','default','dev','pgtest','proto','242')
            changed=subprocess.run(verify,capture_output=True,timeout=8);assert changed.returncode!=0
            call('ip','-6','route','add','table','20391','default','dev','pgtest','proto','242')
            saved_links=(state/'links').read_text();(state/'links').write_text(saved_links.replace('pgtest '+links[0].split()[1],'pgtest 999999'))
            changed=subprocess.run(verify,capture_output=True,timeout=8);assert changed.returncode!=0;(state/'links').write_text(saved_links)
            call(*verify)
            process=subprocess.Popen(monitor,stdout=subprocess.DEVNULL,stderr=subprocess.PIPE);monitors.append(process);time.sleep(.5);assert process.poll()is None
            # A harmless event triggers a fresh complete check instead of a stale verdict.
            call('nft','add','table','inet','unrelated_event');time.sleep(.4);assert process.poll()is None
            call('nft','delete','table','inet','unrelated_event');time.sleep(.4);assert process.poll()is None
            # Existing tagged fw4 policy is changed: event must promptly reject it.
            started=time.monotonic();call('nft','flush','chain','inet','fw4','forward');process.wait(timeout=6);assert process.returncode!=0;event_seconds=time.monotonic()-started
            # Restore exactly this isolated test state; retain a foreign fw4 rule.
            subprocess.run(['nft','-f','-'],input='add rule inet fw4 forward counter comment "foreign-kept"\n'+capture[capture.index('insert rule'):],text=True,check=True,capture_output=True)
            call(*verify)
            process=subprocess.Popen(monitor,stdout=subprocess.DEVNULL,stderr=subprocess.PIPE);monitors.append(process);time.sleep(.4);hang.touch();started=time.monotonic();process.wait(timeout=7);assert process.returncode!=0;hang_seconds=time.monotonic()-started;hang.unlink()
            # Verify mismatched PID birth fails; the supervisor must not signal that process.
            (state/'child').write_text(str(core.pid)+' '+str(int(birth)+1)+'\n');process=subprocess.Popen(monitor,stdout=subprocess.DEVNULL,stderr=subprocess.PIPE);monitors.append(process);process.wait(timeout=6);assert process.returncode!=0
            recover=definitions+'\nSTATE='+str(state)+'\nCORE='+str(pathlib.Path(sys.executable).resolve())+'\nrecover\n'
            subprocess.run(['sh','-s'],input=recover,text=True,check=True,capture_output=True,timeout=10)
            assert core.poll()is None,'PID reuse guard killed unrelated process'
            assert 'passgo_capture'not in call('nft','list','tables')
            assert 'foreign-kept'in call('nft','list','chain','inet','fw4','forward')
            assert (state/'phase').read_text().strip()=='stopped'
            report={'passed':True,'event_detection_seconds':event_seconds,'hung_health_detection_seconds':hang_seconds,'dryrun_unchanged':True,'exclusive_create_preserved_foreign_policy':True,'pid_reuse_preserved':True,'foreign_rule_preserved':True,'actual_supervisor_recovery':True,'scope':'Disposable kernel namespace, real C/Rust/nft with fake Health peer; no WAN or physical fw4 test'}
            print(json.dumps(report))
        finally:
            for process in monitors:
                if process.poll()is None:process.terminate()
                try:process.wait(timeout=5)
                except subprocess.TimeoutExpired:process.kill();process.wait()
            if core.poll()is None:core.terminate()
            try:core.wait(timeout=5)
            except subprocess.TimeoutExpired:core.kill();core.wait()
if __name__=='__main__':
    try:main()
    except subprocess.CalledProcessError as error:
        if error.stderr:print(error.stderr,file=sys.stderr)
        raise
