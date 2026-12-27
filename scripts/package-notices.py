"""Copy required licensing into build artifacts, without project design documents."""
import shutil
import sys
import subprocess
import json
from pathlib import Path

root = Path(__file__).resolve().parents[1]
destination = Path(sys.argv[1]).resolve()
destination.mkdir(parents=True, exist_ok=True)
shutil.copytree(root / 'licenses', destination / 'licenses', dirs_exist_ok=True)
for name in ('LICENSE-MIT', 'LICENSE-APACHE'):
    shutil.copy2(root / name, destination / name)

# Desktop assets and GPUI dependencies are additional to the core's retained
# notices. Resolve the actual build host offline after Cargo has built it.
if list(destination.glob('passgo-desktop*')) or (destination / 'PassGo.app').exists():
    host = next(line.split(': ', 1)[1] for line in subprocess.check_output(['rustc', '-vV'], text=True, encoding='utf-8').splitlines() if line.startswith('host: '))
    graph = json.loads(subprocess.check_output(['cargo', 'metadata', '--locked', '--offline', '--filter-platform', host, '--format-version', '1'], cwd=root, text=True, encoding='utf-8'))
    packages = {p['id']: p for p in graph['packages']}
    nodes = {n['id']: n for n in graph['resolve']['nodes']}
    pending = [p['id'] for p in packages.values() if p['name'] == 'passgo-desktop']
    selected = set()
    while pending:
        item = pending.pop()
        if item in selected:
            continue
        selected.add(item)
        pending.extend(d['pkg'] for d in nodes[item]['deps'] if any(k['kind'] != 'dev' for k in d['dep_kinds']))
    inventory = []
    for item in sorted(selected):
        package = packages[item]
        if item in graph['workspace_members']:
            continue
        source = Path(package['manifest_path']).parent
        files = {p for p in source.iterdir() if p.is_file() and p.name.lower().startswith(('license', 'licence', 'copying', 'notice', 'copyright'))}
        if package.get('license_file') and (source / package['license_file']).is_file():
            files.add(source / package['license_file'])
        target = destination / 'licenses' / 'desktop' / (package['name'] + '-' + package['version'])
        target.mkdir(parents=True, exist_ok=True)
        for notice in files:
            shutil.copy2(notice, target / notice.name)
        inventory.append(f"{package['name']} {package['version']}: {package.get('license') or 'see retained license file'}")
    (destination / 'licenses' / 'DESKTOP-NOTICES.md').write_text('\n'.join(inventory) + '\n', encoding='utf-8')
