"""Give LuCI views and their dependencies a common per-build resource path."""
import json
from pathlib import Path
import re
import shutil
import sys

SOURCE = Path(__file__).resolve().parents[1] / 'platforms/openwrt'


def stage(root, commit):
    if not re.fullmatch('[a-f0-9]{40}', commit):
        raise ValueError('Expected a full Git commit')
    # LuCI's own ?v= suffix only changes when LuCI itself is upgraded.
    namespace = 'passgo_' + commit[:12]
    base = root / 'www/luci-static/resources'
    shared = base / namespace
    views = base / 'view' / namespace
    views.mkdir(parents=True)
    assets = SOURCE / 'resources'
    shutil.copytree(assets, shared, ignore=shutil.ignore_patterns('view'))
    modules = {file.stem for file in shared.glob('*.js')}

    def qualify(match):
        name = match[1]
        if name not in modules:
            raise ValueError(f'Missing LuCI module {name}')
        return f'require {namespace}.{name} as '

    def module(src, dest):
        text = src.read_text(encoding='utf-8')
        text = re.sub(r'require (passgo\w*) as ', qualify, text)
        text = text.replace('passgo.css', namespace + '/passgo.css')
        dest.write_text(text, encoding='utf-8', newline='\n')

    for name in modules:
        module(assets / (name + '.js'), shared / (name + '.js'))
    menu = json.loads((SOURCE / 'menu.json').read_text(encoding='utf-8'))
    for page in menu.values():
        action = page['action']
        if action['type'] == 'view':
            name = action['path'].split('/')[-1]
            module(assets / 'view/passgo' / (name + '.js'), views / (name + '.js'))
            action['path'] = namespace + '/' + name
    destination = root / 'usr/share/luci/menu.d/luci-app-passgo.json'
    destination.parent.mkdir(parents=True, exist_ok=True)
    destination.write_text(json.dumps(menu, ensure_ascii=False), encoding='utf-8')


if __name__ == '__main__':
    stage(Path(sys.argv[1]), sys.argv[2])
