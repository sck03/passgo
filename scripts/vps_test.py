"""Opt-in private VPS test. Credentials are environment-only; output stays in .local.

Required: PASSGO_TEST_HOST, PASSGO_TEST_PORT, PASSGO_TEST_USER,
PASSGO_TEST_PASSWORD, PASSGO_TEST_HOSTKEY_SHA256 (hex SHA256 of the SSH public key).
No firewall, routing or existing service is changed.
"""
import argparse, hashlib, json, os, shlex, socket, subprocess, sys, time, uuid
from pathlib import Path
import paramiko
from protocol_catalog import PROTOCOLS
from ssh_capture import CaptureError, execute

ROOT=Path(__file__).resolve().parents[1]

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--scope', choices=('all', 'remote-loopback', 'h3-repeat'), default='all')
    scope = parser.parse_args().scope
    run_id=uuid.uuid4().hex[:12]
    local=ROOT/'.local'/'remote-tests'/run_id
    local.mkdir(parents=True)
    remote=f'/root/passgo-test-{run_id}'
    host=os.environ['PASSGO_TEST_HOST']
    transport=paramiko.Transport(socket.create_connection((host,int(os.environ['PASSGO_TEST_PORT'])),timeout=15))
    transport.start_client(timeout=15)
    fingerprint=hashlib.sha256(transport.get_remote_server_key().asbytes()).hexdigest()
    if fingerprint!=os.environ['PASSGO_TEST_HOSTKEY_SHA256']:
        transport.close(); raise RuntimeError('SSH host key mismatch')
    transport.auth_password(os.environ['PASSGO_TEST_USER'],os.environ['PASSGO_TEST_PASSWORD'])
    sftp=paramiko.SFTPClient.from_transport(transport)
    def command(args,timeout=30):
        try:
            code, output, error = execute(transport, args, timeout, limit=2 << 20)
        except CaptureError as exc:
            (local / ("incomplete-" + uuid.uuid4().hex + ".private.log")).write_bytes(
                exc.stdout + b"\n--stderr--\n" + exc.stderr)
            raise
        if code:raise RuntimeError(f'remote command failed ({code}): '+error.decode(errors='replace')[:400])
        return output
    sftp.mkdir(remote,mode=0o700)
    sftp.put(str(ROOT/'target/x86_64-unknown-linux-gnu/release/passgo'),remote+'/passgo');sftp.chmod(remote+'/passgo',0o700)
    sftp.put(str(ROOT/'scripts/remote_echo.py'),remote+'/echo.py')
    sftp.put(str(ROOT/'scripts/remote_loopback.py'),remote+'/loopback.py')
    command(f'nohup python3 {shlex.quote(remote+"/echo.py")} {shlex.quote(remote)} >{shlex.quote(remote+"/fixture.log")} 2>&1 </dev/null &')
    ready=None;results=[]
    try:
        for _ in range(40):
            try:
                with sftp.open(remote+'/ready.json') as file:ready=json.load(file)
                break
            except OSError:time.sleep(0.25)
        if ready is None:raise RuntimeError('remote fixture did not start')
        sftp.get(remote+'/server.pem',str(local/'server.pem'))
        with sftp.open(remote+'/device-token.hex') as file:token=file.read().decode().strip()
        config=f'''listen=["127.0.0.1:0"]
upload_bytes_per_second=100000000
[[nodes]]
name="isolated-vps"
host="{host}"
port={ready['port']}
server_name="localhost"
ca_file="server.pem"
token_env="PASSGO_BENCH_TOKEN"
[[rules]]
name="owned-echo"
action="proxy"
cidrs=["127.0.0.0/8","::1/128"]
'''
        (local/'client.toml').write_text(config)
        env=os.environ.copy();env['PASSGO_BENCH_TOKEN']=token;env['TEMP']=str(ROOT/'.local/tmp');env['TMP']=env['TEMP']
        exe=str(ROOT/'target/release/passgo.exe')
        def bench(protocol,carrier,udp=False,size=524288,parallel=1,label=None):
            label=label or f'{protocol}-{carrier}-'+('udp' if udp else 'tcp')
            args=[exe,'bench','--config',str(local/'client.toml'),'--target',f'127.0.0.1:{ready["udp" if udp else "tcp"]}',
                '--protocol',protocol,'--carrier',carrier,'--bytes',str(size),'--parallel',str(parallel)]
            if udp:args.append('--udp')
            start=time.monotonic()
            try:
                done=subprocess.run(args,cwd=ROOT,env=env,capture_output=True,text=True,encoding='utf-8',timeout=135)
                (local/(label+'.log')).write_text(done.stdout+done.stderr,encoding='utf-8')
                result={'case':label,'exit_code':done.returncode,'wall_seconds':time.monotonic()-start}
                if done.returncode==0:result['measurement']=json.loads(done.stdout)
                else:result['error']=done.stderr.strip()
            except subprocess.TimeoutExpired:result={'case':label,'error':'test timeout'}
            results.append(result);print(json.dumps({'case':label,'passed':result.get('exit_code')==0}),flush=True)
        local_h3 = json.loads(command(f'python3 {shlex.quote(remote+"/loopback.py")} {shlex.quote(remote)} {shlex.join(PROTOCOLS)}', timeout=120 * len(PROTOCOLS) + 30))
        (local/'loopback-results.json').write_text(json.dumps(local_h3,indent=2))
        for result in local_h3['tests']:
            print(json.dumps({'path':'VPS loopback','case':result['case'],'passed':result.get('exit_code')==0}),flush=True)
        if scope == 'h3-repeat':
            for iteration in range(3):
                for protocol in PROTOCOLS:
                    bench(protocol,'h3',True,4096,label=f'{protocol}-h3-udp-repeat-{iteration}')
        elif scope == 'all':
            for protocol in PROTOCOLS:
                for carrier in ('h2','h3'):
                    bench(protocol,carrier)
                    bench(protocol,carrier,True,4096)
            for protocol in PROTOCOLS:bench(protocol,'h2',False,262144,4,f'{protocol}-h2-parallel4')
            deadline=time.monotonic()+60;iteration=0
            while time.monotonic()<deadline:
                bench('quota','h2',False,65536,2,f'stability-{iteration}');iteration+=1
        passed = all(item.get('exit_code') == 0 for item in results + local_h3['tests'])
        (local/'results.json').write_text(json.dumps({'schema':1,'all_tests_passed':passed,'path_is_verified_direct':False,'tests':results},indent=2))
    finally:
        if ready:
            command(f'kill -TERM {int(ready["pid"])}')
            for _ in range(50):
                try:sftp.get(remote+'/resources.json',str(local/'resources.json'));break
                except OSError:time.sleep(0.2)
        for name in ('server.log','fixture.log'):
            try:sftp.get(remote+'/'+name,str(local/name))
            except OSError:pass
        sftp.close();transport.close()
    print('Private results: '+str(local),flush=True)
    return 0 if passed else 1

if __name__=='__main__':sys.exit(main())
