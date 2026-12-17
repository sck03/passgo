"""Wrap verified platform bundles in dated archives for a draft preview release."""
import argparse
import hashlib
import json
from pathlib import Path
import zipfile
from build_version import identity

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('source', type=Path)
parser.add_argument('output', type=Path)
args = parser.parse_args()
version = identity()
args.output.mkdir(parents=True, exist_ok=True)
checksums = []
for bundle in sorted(args.source.iterdir()):
    if not bundle.is_dir() or not bundle.name.endswith('-' + version['PASSGO_ARTIFACT']):
        raise SystemExit('Unexpected platform artifact')
    manifest = bundle / 'BUILD.json'
    info = json.loads(manifest.read_text(encoding='utf-8'))
    if info['commit'] != version['PASSGO_COMMIT'] or info['artifact'] != version['PASSGO_ARTIFACT']:
        raise SystemExit('Platform artifact source mismatch')
    for line in (bundle / 'SHA256SUMS').read_text(encoding='ascii').splitlines():
        expected, name = line.split('  ', 1)
        path = bundle / name
        if not path.resolve().is_relative_to(bundle.resolve()) or not path.is_file():
            raise SystemExit('Invalid bundle checksum path')
        if hashlib.sha256(path.read_bytes()).hexdigest() != expected:
            raise SystemExit('Platform artifact checksum mismatch')
    archive = args.output / f'passgo-{bundle.name}.zip'
    with zipfile.ZipFile(archive, 'x', zipfile.ZIP_DEFLATED) as output:
        for path in sorted(bundle.rglob('*')):
            if path.is_symlink():
                raise SystemExit('Unexpected artifact symlink')
            if path.is_file():
                output.write(path, path.relative_to(bundle).as_posix())
    checksums.append(f'{hashlib.sha256(archive.read_bytes()).hexdigest()}  {archive.name}\n')
if len(checksums) != 7:
    raise SystemExit('Expected seven platform bundles')
(args.output / 'SHA256SUMS').write_text(''.join(checksums), encoding='ascii')
