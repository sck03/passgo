"""One source identity for every package built from the same main commit."""
import argparse
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import re
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[1]
PLATFORMS = {'openwrt': 'OpenWrt', 'vps': 'VPS', 'windows': 'Windows', 'linux': 'Linux',
             'macos': 'macOS', 'ios': 'iOS', 'android': 'Android'}


def release_metadata(version, platform, preview=False):
    # Keep the stable tag prefixes recognized by installed updaters.
    prefix = f'preview-{platform}' if preview else platform
    title = f'PassGo {version["PASSGO_PACKAGE"]} · {PLATFORMS[platform]}'
    return {'PASSGO_RELEASE_TAG': f'{prefix}-{version["PASSGO_ARTIFACT"]}',
            'PASSGO_RELEASE_TITLE': title + (' · Preview' if preview else '')}


def git(*args):
    return subprocess.check_output(['git', *args], cwd=ROOT, text=True).strip()


def identity():
    version = tomllib.loads((ROOT / 'Cargo.toml').read_text(encoding='utf-8'))['workspace']['package']['version']
    if not re.fullmatch(r'\d+\.\d+\.\d+', version):
        raise SystemExit('Expected a numeric major.minor.patch workspace version')
    commit, timestamp = git('show', '-s', '--format=%H %ct', 'HEAD').split()
    date = datetime.fromtimestamp(int(timestamp), timezone(timedelta(hours=8))).date().isoformat()
    if git('rev-parse', '--is-shallow-repository') != 'false':
        raise SystemExit('Package builds require full Git history (fetch-depth: 0).')
    build = int(git('rev-list', '--first-parent', '--count', 'HEAD'))
    dirty = bool(git('status', '--porcelain'))
    if os.getenv('GITHUB_ACTIONS') == 'true' and (dirty or commit != os.environ['GITHUB_SHA']):
        raise SystemExit('CI source tree does not match the requested revision')
    revision = commit[:8] + ('-dev' if dirty else '')
    package = f'{version}-r{build}'
    return {'PASSGO_VERSION': version, 'PASSGO_BUILD': str(build), 'PASSGO_PACKAGE': package,
            'PASSGO_LABEL': f'{package} ({date}, {revision})',
            # Keep textual tag order consistent across r99/r100. Installers
            # compare numeric revisions separately for each platform.
            'PASSGO_ARTIFACT': f'v{version}-r{build:06d}-{date}-{revision}',
            'PASSGO_COMMIT': commit, 'PASSGO_DATE': date}


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--github', action='store_true')
    parser.add_argument('--preview', choices=PLATFORMS)
    parser.add_argument('--shell', action='store_true')
    parser.add_argument('--write-manifest', type=Path)
    args = parser.parse_args()
    values = identity()
    if args.write_manifest:
        captured = os.getenv('PASSGO_ARTIFACT')
        if captured is not None and captured != values['PASSGO_ARTIFACT']:
            raise SystemExit('Source changed during the build; rebuild before packaging')
        args.write_manifest.write_text(json.dumps({'schema': 1, 'commit': values['PASSGO_COMMIT'],
            'version': values['PASSGO_VERSION'], 'build': int(values['PASSGO_BUILD']),
            'date': values['PASSGO_DATE'], 'timezone': 'UTC+8', 'label': values['PASSGO_LABEL'],
            'artifact': values['PASSGO_ARTIFACT']}) + '\n', encoding='utf-8')
    elif args.github:
        if args.preview:
            values.update(release_metadata(values, args.preview, preview=True))
        with open(os.environ['GITHUB_ENV'], 'a', encoding='utf-8') as env:
            for key, value in values.items():
                print(f'{key}={value}', file=env)
        with open(os.environ['GITHUB_STEP_SUMMARY'], 'a', encoding='utf-8') as summary:
            print('### PassGo v' + values['PASSGO_LABEL'] + ' · UTC+8', file=summary)
        print(values['PASSGO_LABEL'])
    elif args.shell:
        import shlex
        for key, value in values.items():
            print(f'export {key}={shlex.quote(value)}')
    else:
        print(json.dumps(values))
