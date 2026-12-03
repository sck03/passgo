"""Build an offline dependency inventory from cargo metadata and retain upstream notices."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil

ROOT = Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('metadata', type=Path)
    args = parser.parse_args()
    graph = json.loads(args.metadata.read_text(encoding='utf-8-sig'))
    members = set(graph['workspace_members'])
    packages = sorted((p for p in graph['packages'] if p['id'] not in members),
                      key=lambda p: (p['name'], p['version']))
    lock_hash = hashlib.sha256((ROOT / 'Cargo.lock').read_bytes()).hexdigest()
    lines = ['# Third-party dependency inventory', '',
             'Generated from `Cargo.lock` and offline `cargo metadata`. Includes platform-specific, build and test dependencies; it is not a claim that every package is linked into every binary.', '',
             f'Cargo.lock SHA-256: `{lock_hash}`.', '',
             'Upstream license identifiers are copied from package manifests. Available top-level license/copyright/notice files are retained verbatim under `licenses/third-party/`. Review the actual target and packaged files before distribution. Wintun is not bundled; its separate distribution terms apply when supplied by a user or installer.', '',
             'Local patches and retained upstream sources are described in [vendor/PATCHES.md](vendor/PATCHES.md). Runtime OS libraries, fonts and icons are not relicensed by these Rust manifest identifiers. Current builds use system Win32 controls; no .NET, WebView2 or Windows App SDK package is included by this workspace.', '',
             '| Package | Version | Manifest license | Retained notices |',
             '|---|---|---|---|']
    missing = []
    for package in packages:
        source = Path(package['manifest_path']).parent
        candidates = {p for p in source.iterdir() if p.is_file() and
                      p.name.lower().startswith(('license', 'licence', 'copying', 'notice', 'copyright'))}
        if package.get('license_file'):
            explicit = source / package['license_file']
            if explicit.is_file():
                candidates.add(explicit)
        folder = Path('licenses/third-party') / f'{package["name"]}-{package["version"]}'
        links = []
        for item in sorted(candidates):
            destination = ROOT / folder / item.name
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(item, destination)
            links.append(f'[{item.name}]({(folder / item.name).as_posix()})')
        if not links:
            missing.append(f'{package["name"]} {package["version"]}')
        license_id = (package.get('license') or 'not specified').replace('|', '\\|')
        lines.append(f'| {package["name"]} | {package["version"]} | {license_id} | {", ".join(links) or "See upstream source"} |')
    lines.extend(['', f'Inventory: {len(packages)} dependency packages.', '',
                  'Regenerate after changing the lockfile:', '', '```text',
                  'cargo metadata --locked --offline --format-version 1 > .local/dependencies.json',
                  'python scripts/dependency_notices.py .local/dependencies.json', '```', ''])
    if missing:
        lines.extend(['Packages without a top-level notice in the cached source: ' + ', '.join(missing) + '.', ''])
    (ROOT / 'THIRD-PARTY.md').write_text('\n'.join(lines), encoding='utf-8')
    print(json.dumps({'packages': len(packages), 'without_top_level_notice': missing}))


if __name__ == '__main__':
    main()
