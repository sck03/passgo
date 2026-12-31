"""Local release fixture: never changes host routes, DNS or existing services."""
import hashlib, json, os, socket, subprocess, time, uuid
from contextlib import nullcontext
from pathlib import Path
ROOT=Path(__file__).resolve().parents[1]
EXE = Path(os.environ.get("PASSGO_TEST_BINARY", ROOT / "target/release" / ("passgo.exe" if os.name == "nt" else "passgo")))
CONTROL_VERSION = 3
def port():
    with socket.socket() as sock:sock.bind(('127.0.0.1',0));return sock.getsockname()[1]
def main():
    root=ROOT/'.local/tests'/('restart-'+uuid.uuid4().hex);root.mkdir(parents=True)
    endpoint=(r'\\.\pipe\pg-restart-'+root.name) if os.name=='nt' else str(root/'control.sock')
    env=os.environ.copy();env['PASSGO_FIXTURE_TOKEN']='11'*32
    def config(name,listen):
        path=root/(name+'.toml');path.write_text(f"listen=['127.0.0.1:{listen}']\ncontrol='{endpoint}'\n[dns]\nlisten='127.0.0.1:0'\ndirect_resolver='127.0.0.1:9'\nproxy_resolver='127.0.0.1:9'\nfake_ip_store='restart-fakeip.db'\n[[nodes]]\nname='fixture'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken_env='PASSGO_FIXTURE_TOKEN'\n",encoding='utf-8');return path
    original=config('original',port());replacement=config('replacement',port())
    def call(*args,expected=None,check=True):
        command=[EXE,'control','--endpoint',endpoint]
        if expected:command+=['--expected-instance',expected['instance'],'--expected-generation',str(expected['generation'])]
        result=subprocess.run(command+list(map(str,args)),cwd=ROOT,env=env,capture_output=True,text=True,encoding="utf-8",timeout=45)
        if check and result.returncode:raise RuntimeError(result.stderr)
        return json.loads(result.stdout) if check else result
    def wait(predicate):
        deadline=time.monotonic()+12
        while time.monotonic()<deadline:
            if process.poll() is not None:
                raise RuntimeError("daemon exited: "+(root/"daemon.log").read_text(encoding="utf-8"))
            try:
                value=call('status')
                if predicate(value):return value
            except (RuntimeError,json.JSONDecodeError):pass
            time.sleep(.1)
        raise RuntimeError('daemon state timeout')
    def rpc(s,kind,**values):
        data=json.dumps({"version":CONTROL_VERSION,"command":dict(type=kind,expected_instance=s['instance'],
            expected_generation=s['generation'],active_revision=s['active_revision'],**values)}).encode()+b'\n'
        if os.name=='nt':
            with open(endpoint,'r+b',buffering=0) as pipe:
                pipe.write(data)
                return json.loads(pipe.readline())
        with socket.socket(socket.AF_UNIX) as sock:
            sock.settimeout(12);sock.connect(endpoint);sock.sendall(data)
            return json.loads(sock.makefile('rb').readline())
    log=open(root/'daemon.log','w',encoding='utf-8')
    process=subprocess.Popen([EXE,'client','--config',original,'--reload'],cwd=ROOT,env=env,stdout=log,stderr=log)
    try:
        before=wait(lambda s:s['running'])
        same=call('restart',original,expected=before)
        assert same['instance']!=before['instance'] and same['running']
        before=same
        previous=original.read_bytes()
        rejected=call('apply',replacement,expected=before,check=False)
        assert rejected.returncode and 'SWITCH_REQUIRES_RESTART' in rejected.stderr and original.read_bytes()==previous
        for kind in ['apply_file','restart_file']:
            assert rpc(before,kind,path=str(original),source_revision='0'*64)['error']=='SOURCE_REVISION_CONFLICT'
        # A polling client can still hold an old pipe handle during the handoff.
        with open(endpoint, 'r+b', buffering=0) if os.name == 'nt' else nullcontext() as reader:
            if reader is not None:
                reader.write(json.dumps({"version":CONTROL_VERSION,"command":{"type":"snapshot"}}).encode()+b'\n')
            after=call('restart',replacement,expected=before)
        assert after['instance']!=before['instance'] and after['running']
        after=call('restart',original,expected=after)
        assert after['profile_id']==before['profile_id']
        rejected=call('stop',expected=before,check=False)
        assert rejected.returncode and 'INSTANCE_CONFLICT' in rejected.stderr
        assert call('status')['running']
        with socket.socket() as occupied:
            occupied.bind(('127.0.0.1',0));occupied.listen();bad=config('occupied',occupied.getsockname()[1])
            for running in (True,False):
                if not running: after=call('stop',expected=after)
                failed=call('restart',bad,expected=after,check=False)
                assert failed.returncode and 'LISTENER_BIND_FAILED' in failed.stderr
                restored=call('status')
                assert restored['instance']==after['instance'] and restored['generation']==after['generation']
                assert restored['running']==running
        # File owner remains the daemon even while stopped. A reviewed save
        # must not silently activate via --reload or a late automatic write.
        def save(state,values):
            request=json.dumps(dict(version=1,action=dict(type='save',revision=state.get('pending_revision') or state['active_revision'],
                values=values,output=None))).encode()
            ticket=hashlib.sha256(request).hexdigest()
            staged=original.with_name(original.name+'.passgo-edit-'+ticket)
            staged.write_bytes(request)
            receipt=rpc(state,'save_profile',ticket=ticket)
            assert receipt['error'] is None, receipt['error']
            saved=receipt['snapshot']
            assert not staged.exists() and saved['running']==state['running'] and saved['pending_revision']
            return saved
        saved=save(after,{'transport.udp_mode':'stream-dgram'})
        stamp=original.stat().st_mtime_ns
        same=save(saved,{'transport.udp_mode':'stream-dgram'})
        assert same['generation']==saved['generation'] and original.stat().st_mtime_ns==stamp
        time.sleep(1.35)
        assert call('status')['active_revision']==after['active_revision']
        # Runtime settings must not overwrite a staged revision. If another
        # editor restores the active bytes the pending revision must disappear.
        pending=original.read_bytes()
        failed=call('limit',123456,expected=saved,check=False)
        assert failed.returncode and 'CONFIG_FILE_CONFLICT' in failed.stderr and original.read_bytes()==pending
        original.write_bytes(previous)
        restored=wait(lambda s:not s.get('pending_revision') and s['generation']>saved['generation'])
        assert not restored['running'] and restored['active_revision']==after['active_revision']
        saved=save(restored,{'transport.udp_mode':'stream-dgram'})
        data=original.read_bytes()
        loaded=call('apply',original,expected=saved)
        assert loaded['active_revision']==saved['pending_revision'] and original.read_bytes()==data
        active=call('start',expected=loaded)
        saved=save(active,{'transport.congestion':'bbr'})
        refused=call('apply',original,expected=saved,check=False)
        assert refused.returncode and 'LISTENER_RESTART_REQUIRED' in refused.stderr
        active=call('restart',original,expected=saved)
        assert active['active_revision']==saved['pending_revision']
        data=original.read_bytes()
        original.write_bytes(b'x'*(1024*1024+1))
        time.sleep(1.3)
        assert call('status')['instance']==active['instance']
        original.unlink()
        time.sleep(1.3)
        assert call('status')['running']
        original.write_bytes(data+b'\n')
        wait(lambda s:s['generation']>active['generation'] and s['running'])
        assert (root/'restart-fakeip.db').is_file()
        report={'shared_fakeip_store':True,'restart_same_and_back':True,'stale_instance_rejected':True,
            'listener_failure_running_and_stopped':True,'guarded_file_save':True,'external_revert':True,'reload_recovery':True,
            'host_network_changed':False}
        reports=ROOT/'.local/reports';reports.mkdir(parents=True,exist_ok=True)
        (reports/'refactor-restart.json').write_text(json.dumps(report,indent=2),encoding='utf-8');print(json.dumps(report))
    finally:
        process.terminate();process.wait(timeout=10);log.close()
if __name__=='__main__':main()
