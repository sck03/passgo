"""Wrap verified platform bundles in dated archives for a draft preview release."""
import argparse
import hashlib
import json
from pathlib import Path
import zipfile
from build_version import identity

BUNDLES = {
    'windows': ['windows-x86_64'],
    'linux': ['linux-x86_64'],
    'macos': ['macos-aarch64', 'macos-x86_64'],
    'android': ['android-debug-apks'],
    'ios': ['ios-unsigned'],
}


def digest(path):
    checksum = hashlib.sha256()
    with path.open('rb') as source:
        for block in iter(lambda: source.read(1024 * 1024), b''):
            checksum.update(block)
    return checksum.hexdigest()


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--platform', required=True, choices=BUNDLES)
parser.add_argument('source', type=Path)
parser.add_argument('output', type=Path)
args = parser.parse_args()
version = identity()
bundles = sorted(args.source.iterdir())
expected_bundles = {f'{name}-{version["PASSGO_ARTIFACT"]}' for name in BUNDLES[args.platform]}
if {p.name for p in bundles} != expected_bundles:
    raise SystemExit('Missing or unexpected platform artifact')
verified = []
for bundle in bundles:
    if bundle.is_symlink() or not bundle.is_dir():
        raise SystemExit('Invalid bundle directory')
    files = {}
    for path in bundle.rglob('*'):
        if path.is_symlink():
            raise SystemExit('Unexpected artifact symlink')
        if path.is_file():
            files[path.relative_to(bundle).as_posix()] = path
    manifest = bundle / 'BUILD.json'
    info = json.loads(manifest.read_text(encoding='utf-8'))
    if info['commit'] != version['PASSGO_COMMIT'] or info['artifact'] != version['PASSGO_ARTIFACT']:
        raise SystemExit('Platform artifact source mismatch')
    pending = set(files) - {'SHA256SUMS'}
    for line in files['SHA256SUMS'].read_text(encoding='utf-8').splitlines():
        expected, name = line.split('  ', 1)
        if name not in pending:
            raise SystemExit('Invalid or duplicate bundle checksum path')
        pending.remove(name)
        if digest(files[name]) != expected:
            raise SystemExit('Platform artifact checksum mismatch')
    if pending or len(files) < 3:
        raise SystemExit('Missing bundle checksums or payload')
    verified.append((bundle.name, files))

args.output.mkdir(parents=True, exist_ok=False)
checksums = []
for bundle_name, files in verified:
    archive = args.output / f'passgo-{bundle_name}.zip'
    with zipfile.ZipFile(archive, 'x', zipfile.ZIP_DEFLATED) as output:
        for name, path in sorted(files.items()):
            # Actions artifact downloads normalize file modes.
            if args.platform in ('linux', 'macos') and path.name in ('passgo', 'passgo-desktop'):
                path.chmod(0o755)
            output.write(path, name)
    checksums.append(f'{digest(archive)}  {archive.name}\n')
(args.output / 'SHA256SUMS').write_text(''.join(checksums), encoding='ascii', newline='\n')
