"""Local release fixture: never changes host routes, DNS or existing services."""
import json, os, socket, subprocess, time, uuid
from contextlib import nullcontext
from pathlib import Path
ROOT=Path(__file__).resolve().parents[1]
EXE=ROOT/'target/release'/('passgo.exe' if os.name=='nt' else 'passgo')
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
    log=open(root/'daemon.log','w',encoding='utf-8')
    process=subprocess.Popen([EXE,'client','--config',original],cwd=ROOT,env=env,stdout=log,stderr=log)
    try:
        before=wait(lambda s:s['running'])
        # A polling client can still hold an old pipe handle during the handoff.
        with open(endpoint, 'r+b', buffering=0) if os.name == 'nt' else nullcontext() as reader:
            if reader is not None:
                reader.write(b'{"version":2,"command":{"type":"snapshot"}}\n')
            call('restart',replacement,expected=before)
            after=wait(lambda s:s['instance']!=before['instance'] and s['running'])
        rejected=call('stop',expected=before,check=False)
        assert rejected.returncode and 'INSTANCE_CONFLICT' in rejected.stderr
        assert call('status')['running']
        with socket.socket() as occupied:
            occupied.bind(('127.0.0.1',0));occupied.listen();bad=config('occupied',occupied.getsockname()[1])
            call('restart',bad,expected=after)
            restored=wait(lambda s:s['instance']==after['instance'] and s['running'])
            assert restored['generation']>after['generation']
        assert (root/'restart-fakeip.db').is_file()
        report={'shared_fakeip_store':True,'restart':True,'stale_instance_rejected':True,'listener_failure_rollback':True,'host_network_changed':False}
        (ROOT/'.local/reports/refactor-restart.json').write_text(json.dumps(report,indent=2),encoding='utf-8');print(json.dumps(report))
    finally:
        process.terminate();process.wait(timeout=10);log.close()
if __name__=='__main__':main()
