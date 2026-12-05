"""Write portable checksums for an already assembled package directory."""
import hashlib
import sys
from pathlib import Path

destination = Path(sys.argv[1]).resolve(strict=True)
manifest = destination / 'SHA256SUMS'
entries = []
for path in sorted(destination.rglob('*')):
    if not path.is_file() or path == manifest:
        continue
    if not path.resolve().is_relative_to(destination):
        raise ValueError('Package file points outside its directory')
    name = path.relative_to(destination).as_posix()
    if '\n' in name or '\r' in name or '\\' in name:
        raise ValueError('Package filename cannot be represented in SHA256SUMS')
    checksum = hashlib.sha256()
    with path.open('rb') as source:
        for block in iter(lambda: source.read(1024 * 1024), b''):
            checksum.update(block)
    entries.append(f'{checksum.hexdigest()}  {name}\n')
if not entries:
    raise ValueError('Package contains no files')
with manifest.open('w', encoding='utf-8', newline='\n') as output:
    output.writelines(entries)
