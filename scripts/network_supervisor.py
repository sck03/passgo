"""Opt-in host TUN supervisor. No changes without --apply. Journal recovery is CAS-based."""
import argparse
import contextlib
import ipaddress
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import time

TABLE = 20390
PRIORITY = 12000


def command(args, *, data=None, check=True):
    result = subprocess.run(args, input=data, text=True, encoding='utf-8', capture_output=True,
                            timeout=15, creationflags=0x08000000 if os.name == 'nt' else 0)
    if check and result.returncode:
        raise RuntimeError(f'{Path(args[0]).name} operation failed ({result.returncode})')
    return result.stdout.strip()


def atomic(path, value):
    temporary = path.with_suffix('.new')
    with temporary.open('w', encoding='utf-8') as output:
        os.chmod(temporary, 0o600)
        json.dump(value, output, separators=(',', ':'))
        output.flush()
        os.fsync(output.fileno())
    os.replace(temporary, path)
    if os.name != 'nt':
        fd = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)


@contextlib.contextmanager
def lock(directory):
    directory.mkdir(parents=True, exist_ok=True)
    if directory.is_symlink():
        raise RuntimeError('linked state directory refused')
    if os.name != 'nt':
        if directory.stat().st_uid != os.geteuid():
            raise RuntimeError('state directory belongs to another user')
        os.chmod(directory, 0o700)
    else:
        Windows().ps("$d=Get-Item -LiteralPath $p.path; if($d.Attributes -band [IO.FileAttributes]::ReparsePoint){throw 'linked state refused'}; $sid=[Security.Principal.WindowsIdentity]::GetCurrent().User; $old=Get-Acl -LiteralPath $p.path; if($old.GetOwner([Security.Principal.SecurityIdentifier]) -ne $sid){throw 'state owner mismatch'}; $a=[Security.AccessControl.DirectorySecurity]::new(); $a.SetOwner($sid); $a.SetAccessRuleProtection($true,$false); foreach($id in @($sid.Value,'S-1-5-18','S-1-5-32-544')){$r=[Security.AccessControl.FileSystemAccessRule]::new([Security.Principal.SecurityIdentifier]::new($id),'FullControl','ContainerInherit,ObjectInherit','None','Allow');$a.AddAccessRule($r)};Set-Acl -LiteralPath $p.path -AclObject $a", {'path': str(directory)})
    path = directory / 'owner.lock'
    if path.is_symlink():
        raise RuntimeError('linked lock refused')
    with path.open('a+b') as held:
        held.seek(0)
        held.write(b'0')
        held.flush()
        held.seek(0)
        if os.name == 'nt':
            import msvcrt
            while True:
                try:
                    msvcrt.locking(held.fileno(), msvcrt.LK_NBLCK, 1)
                    break
                except OSError:
                    time.sleep(.2)
        else:
            import fcntl
            fcntl.flock(held, fcntl.LOCK_EX)
        try:
            yield
        finally:
            if os.name == 'nt':
                held.seek(0)
                msvcrt.locking(held.fileno(), msvcrt.LK_UNLCK, 1)
            else:
                fcntl.flock(held, fcntl.LOCK_UN)


class Journal:
    def __init__(self, path, backend):
        self.path, self.backend = Path(path), backend
        self.entries = []
        if self.path.exists():
            if self.path.is_symlink() or self.path.stat().st_size > 262144:
                raise RuntimeError('invalid journal')
            state = json.loads(self.path.read_text(encoding='utf-8'))
            if state.get('version') != 1 or len(state['entries']) > 64:
                raise RuntimeError('invalid journal version/size')
            self.entries = state['entries']

    def save(self):
        atomic(self.path, {'version': 1, 'entries': self.entries})

    def apply(self, key, after, require_absent=False):
        before = self.backend.read(key)
        if before == after:
            return  # Borrow an existing identical setting; never acquire its ownership.
        if require_absent and before is not None:
            raise RuntimeError('existing network setting conflicts')
        self.entries.append({'key': key, 'before': before, 'after': after})
        self.save()  # Write ahead of every individual OS mutation.
        self.backend.write(key, after)
        if self.backend.read(key) != after:
            raise RuntimeError('network setting was not confirmed')

    def recover(self):
        conflicts = []
        for entry in reversed(self.entries):
            try:
                if getattr(self.backend, 'obsolete', lambda key: False)(entry['key']):
                    self.entries.remove(entry)
                    self.save()
                    continue
                current = self.backend.read(entry['key'])
                if current == entry['after']:
                    self.backend.write(entry['key'], entry['before'])
                    if self.backend.read(entry['key']) != entry['before']:
                        raise RuntimeError('rollback did not read back')
                elif current != entry['before']:
                    raise RuntimeError('setting changed by another owner')
                self.entries.remove(entry)
                self.save()
            except Exception:
                conflicts.append(entry['key'])
        if conflicts:
            raise RuntimeError('rollback conflict; journal retained for explicit review')


class Linux:
    def ip(self, family, *args):
        return command(['ip', '-' + str(family), *args])

    def validate(self, key):
        if key.get('family') not in (4, 6):
            raise ValueError('invalid address family')
        if key['kind'] == 'route' and key.get('table') != TABLE:
            raise ValueError('unexpected route table')
        if key['kind'] == 'rule' and key.get('priority') not in (PRIORITY, PRIORITY + 1):
            raise ValueError('unexpected rule priority')
        if 'device' in key and not re.fullmatch(r'[A-Za-z0-9-]{1,32}', key['device']):
            raise ValueError('invalid interface')

    def read(self, key):
        self.validate(key)
        kind, family = key['kind'], key['family']
        if kind == 'route':
            rows = [r for r in json.loads(self.ip(family, '-j', 'route', 'show', 'table', 'all')) if str(r.get('table')) == str(TABLE)]
            if not rows:
                return None
            if len(rows) != 1 or rows[0].get('dst') != 'default':
                return {'conflict': True}
            return {'device': rows[0].get('dev'), 'protocol': str(rows[0].get('protocol'))}
        if kind == 'rule':
            rows = [r for r in json.loads(self.ip(family, '-j', 'rule', 'show')) if r.get('priority') == key['priority']]
            if not rows:
                return None
            if len(rows) != 1:
                return {'conflict': True}
            r = rows[0]
            mark = r.get('fwmark')
            return {'table': str(r.get('table')), 'mark': int(str(mark), 0) if mark is not None else None}
        if kind in ('dns', 'domain', 'default-route'):
            if self.link_index(key['device']) != key['link_index']:
                return {'conflict': True}
            text = command(['resolvectl', kind, key['device']])
            return text.partition(':')[2].strip().split() or (['no'] if kind == 'default-route' else [])
        raise ValueError('unknown journal operation')

    def link_index(self, name):
        rows = json.loads(command(['ip', '-j', 'link', 'show']))
        return next((r['ifindex'] for r in rows if r['ifname'] == name), None)

    def obsolete(self, key):
        self.validate(key)
        return key['kind'] in ('dns', 'domain', 'default-route') and self.link_index(key['device']) is None

    def write(self, key, value):
        self.validate(key)
        kind, family = key['kind'], key['family']
        if kind == 'route':
            if value is None:
                self.ip(family, 'route', 'del', 'table', str(TABLE), 'default')
            else:
                if value.get('protocol') != '186' or not re.fullmatch(r'[A-Za-z0-9-]{1,32}', value['device']):
                    raise ValueError('invalid route owner')
                self.ip(family, 'route', 'add', 'table', str(TABLE), 'default', 'dev', value['device'], 'proto', '186')
        elif kind == 'rule':
            args = ['rule', 'add' if value else 'del', 'priority', str(key['priority'])]
            if value:
                if value not in ({'table': 'main', 'mark': TABLE}, {'table': str(TABLE), 'mark': None}):
                    raise ValueError('invalid rule')
                if value['mark'] is not None:
                    args += ['fwmark', str(value['mark'])]
                args += ['lookup', value['table']]
            self.ip(family, *args)
        elif kind in ('dns', 'domain', 'default-route'):
            if kind == 'dns':
                for ip in value:
                    ipaddress.ip_address(ip)
            elif kind == 'domain' and value not in ([], ['~.']):
                raise ValueError('unexpected DNS domain ownership')
            elif kind == 'default-route' and value not in ([], ['yes'], ['no']):
                raise ValueError('invalid default route')
            command(['resolvectl', kind, key['device'], *(value or [''])])
        else:
            raise ValueError('unknown operation')

    def setup(self, journal, plan, interface):
        for family in (4, 6):
            journal.apply({'kind': 'route', 'family': family, 'table': TABLE}, {'device': plan['name'], 'protocol': '186'}, True)
            journal.apply({'kind': 'rule', 'family': family, 'priority': PRIORITY}, {'table': 'main', 'mark': TABLE}, True)
            journal.apply({'kind': 'rule', 'family': family, 'priority': PRIORITY + 1}, {'table': str(TABLE), 'mark': None}, True)
        index = self.link_index(plan['name'])
        if index is None:
            raise RuntimeError('TUN disappeared before DNS capture')
        for kind, after in [('dns', [plan['dns4'], plan['dns6']]), ('domain', ['~.']), ('default-route', ['yes'])]:
            journal.apply({'kind': kind, 'family': 4, 'device': plan['name'], 'link_index': index}, after)


class Windows:
    def ps(self, script, values):
        # Structured data travels on stdin, never interpolated as shell source.
        wrapper = "$ErrorActionPreference='Stop'; $p=[Console]::In.ReadToEnd()|ConvertFrom-Json; " + script
        return command(['powershell.exe', '-NoProfile', '-NonInteractive', '-Command', wrapper], data=json.dumps(values))

    def read(self, key):
        if key['kind'] == 'route':
            ipaddress.ip_network(key['prefix'])
            result = self.ps("$r=@(Get-NetRoute -DestinationPrefix $p.prefix -ErrorAction SilentlyContinue); if($r.Count -eq 1){[ordered]@{interface=[int]$r[0].InterfaceIndex;hop=$r[0].NextHop;metric=[int]$r[0].RouteMetric}|ConvertTo-Json -Compress}elseif($r.Count){'{\"conflict\":true}'}else{'null'}", key)
        elif key['kind'] == 'dns' and int(key['interface']) > 0:
            result = self.ps("$a=Get-NetAdapter -InterfaceIndex $p.interface; $g=$a.InterfaceGuid.ToString('B');$r=@{};foreach($f in @('IPv4','IPv6')){$service=if($f -eq 'IPv4'){'Tcpip'}else{'Tcpip6'};$v=(Get-ItemProperty -LiteralPath ('HKLM:\\SYSTEM\\CurrentControlSet\\Services\\'+$service+'\\Parameters\\Interfaces\\'+$g) -Name NameServer -ErrorAction SilentlyContinue).NameServer;$servers=@();if($v){$servers=@((Get-DnsClientServerAddress -InterfaceIndex $p.interface -AddressFamily $f).ServerAddresses)};$r[$f]=@{automatic=(!$v);servers=$servers}};$r|ConvertTo-Json -Compress -Depth 4", key)
        else:
            raise ValueError('unknown Windows setting')
        return json.loads(result)

    def write(self, key, value):
        if key['kind'] == 'route':
            network = ipaddress.ip_network(key['prefix'])
            if network.prefixlen != 1:
                raise ValueError('only split defaults are owned')
            if value is None:
                self.ps('Get-NetRoute -DestinationPrefix $p.key.prefix | Remove-NetRoute -Confirm:$false', {'key': key})
            else:
                if int(value['interface']) <= 0 or int(value['metric']) != 5:
                    raise ValueError('invalid owned route')
                ipaddress.ip_address(value['hop'])
                self.ps('New-NetRoute -DestinationPrefix $p.key.prefix -InterfaceIndex $p.value.interface -NextHop $p.value.hop -RouteMetric $p.value.metric -PolicyStore ActiveStore | Out-Null', {'key': key, 'value': value})
        elif key['kind'] == 'dns' and int(key['interface']) > 0:
            for family in ('IPv4', 'IPv6'):
                for server in value[family]['servers']:
                    if ipaddress.ip_address(server).version != int(family[-1]):
                        raise ValueError('DNS family mismatch')
            self.ps("foreach($f in @('IPv4','IPv6')){$v=$p.value.$f;$c=Get-DnsClientServerAddress -InterfaceIndex $p.key.interface -AddressFamily $f;if($v.automatic){$c|Set-DnsClientServerAddress -ResetServerAddresses}else{$c|Set-DnsClientServerAddress -ServerAddresses $v.servers}}", {'key': key, 'value': value})
        else:
            raise ValueError('unknown Windows setting')

    def setup(self, journal, plan, interface):
        index = int(self.ps('(Get-NetAdapter -Name $p.name).InterfaceIndex', {'name': plan['name']}))
        for prefix in ('0.0.0.0/1', '128.0.0.0/1', '::/1', '8000::/1'):
            journal.apply({'kind': 'route', 'prefix': prefix}, {'interface': index, 'hop': '::' if ':' in prefix else '0.0.0.0', 'metric': 5}, True)
        journal.apply({'kind': 'dns', 'interface': interface}, {f'IPv{family}': {'servers': [plan[f'dns{family}']], 'automatic': False} for family in (4, 6)})


def validate_bootstrap(plan):
    resolvers = plan.get('bootstrap_resolvers', [None] * len(plan['nodes']))
    if len(resolvers) != len(plan['nodes']):
        raise RuntimeError('invalid bootstrap plan')
    for node, resolver in zip(plan['nodes'], resolvers):
        try:
            ipaddress.ip_address(node)
        except ValueError:
            if not resolver:
                raise RuntimeError('domain node requires protected explicit bootstrap DNS')
            peer = ipaddress.ip_address(resolver)
            if peer.is_unspecified or peer.is_multicast:
                raise RuntimeError('invalid bootstrap resolver')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--core', type=Path)
    parser.add_argument('--config', type=Path)
    parser.add_argument('--state-dir', type=Path, required=True)
    parser.add_argument('--interface-index', type=int, default=0, help='Windows physical egress interface')
    parser.add_argument('--apply', action='store_true')
    parser.add_argument('--recover', action='store_true')
    parser.add_argument('--watch', action='store_true', help=argparse.SUPPRESS)
    args = parser.parse_args()
    backend = Windows() if os.name == 'nt' else Linux()
    directory = args.state_dir.resolve()
    if not (args.apply or args.recover or args.watch):
        if not args.core or not args.config:
            parser.error('--core and --config are required')
        print(command([str(args.core.resolve()), 'network-plan', '--config', str(args.config.resolve())]))
        print('Preview only. --apply enables owned routes/DNS and an independent recovery watcher.')
        return
    with lock(directory):
        journal = Journal(directory / 'journal.json', backend)
        journal.recover()
        if args.recover or args.watch:
            return
        if not args.core or not args.config:
            parser.error('--core and --config are required')
        core, config = args.core.resolve(), args.config.resolve()
        plan = json.loads(command([str(core), 'network-plan', '--config', str(config)]))
        if plan['version'] != 1 or not re.fullmatch(r'[A-Za-z0-9-]{1,32}', plan['name']) or not plan.get('control'):
            raise RuntimeError('managed capture requires a named TUN and local control endpoint')
        validate_bootstrap(plan)
        if os.name == 'nt' and args.interface_index <= 0:
            raise RuntimeError('select a physical egress interface with --interface-index')
        environment = os.environ.copy()
        environment['PASSGO_EGRESS'] = str(args.interface_index if os.name == 'nt' else TABLE)
        log = (directory / 'daemon.log').open('ab')
        stop = False
        def on_signal(*_):
            nonlocal stop
            stop = True
        signal.signal(signal.SIGINT, on_signal)
        signal.signal(signal.SIGTERM, on_signal)
        watcher_log = (directory / 'recovery.log').open('ab')
        subprocess.Popen([sys.executable, str(Path(__file__).resolve()), '--watch', '--state-dir', str(directory)],
                         stdin=subprocess.DEVNULL, stdout=watcher_log, stderr=watcher_log,
                         start_new_session=os.name != 'nt', creationflags=0x08000008 if os.name == 'nt' else 0)
        process = subprocess.Popen([str(core), 'client', '--config', str(config)], env=environment,
                                   stdout=log, stderr=log, creationflags=0x08000000 if os.name == 'nt' else 0)
        try:
            for _ in range(60):
                if process.poll() is not None or stop:
                    raise RuntimeError('core exited during startup')
                try:
                    state = json.loads(command([str(core), 'control', '--endpoint', plan['control'], 'status']))
                    if state.get('running'):
                        backend.setup(journal, plan, args.interface_index)
                        break
                except (RuntimeError, ValueError):
                    if journal.entries:
                        raise
                time.sleep(.25)
            else:
                raise RuntimeError('core/TUN readiness timeout')
            print('Owned dual-stack capture active; Ctrl+C restores recorded settings.', flush=True)
            while process.poll() is None and not stop:
                state = json.loads(command([str(core), 'control', '--endpoint', plan['control'], 'status']))
                if not state.get('running'):
                    break
                time.sleep(1)
        finally:
            try:
                journal.recover()  # Restore DNS while the owned TUN still exists.
            finally:
                process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill(); process.wait()
                log.close(); watcher_log.close()


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        print(str(error), file=sys.stderr)
        sys.exit(1)
