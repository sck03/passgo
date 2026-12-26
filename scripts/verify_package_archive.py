"""Verify a CI package in place, without duplicating its SDK or application binaries."""
import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import zipfile


def digest(stream):
    value = hashlib.sha256()
    while chunk := stream.read(131072):
        value.update(chunk)
    return value.hexdigest()


def relative(name):
    path = PurePosixPath(name)
    if path.is_absolute() or '..' in path.parts or '\\' in name or ':' in name:
        raise ValueError('Package path escapes its archive')
    return path.as_posix()


def verify(path):
    with path.open('rb') as stream:
        archive_sha = digest(stream)
    with zipfile.ZipFile(path) as archive:
        entries = archive.infolist()
        if len(entries) > 10000 or sum(entry.file_size for entry in entries) > 4 * 1024**3:
            raise ValueError('Package exceeds its file or byte boundary')
        names = {relative(entry.filename): entry for entry in entries if not entry.is_dir()}
        if len(names) != sum(not entry.is_dir() for entry in entries):
            raise ValueError('Duplicate package entries')
        metadata = sorted((name for name in names if PurePosixPath(name).name == 'BUILD.json'), key=len)
        if not metadata or names[metadata[0]].file_size > 65536:
            raise ValueError('Package has no bounded build identity')
        raw = json.loads(archive.read(names[metadata[0]]))
        identity = {'commit': raw.get('commit', raw.get('PASSGO_COMMIT')),
            'build': int(raw.get('build', raw.get('PASSGO_BUILD', 0)))}
        if not re.fullmatch('[0-9a-f]{40}', identity['commit'] or '') or identity['build'] < 1:
            raise ValueError('Invalid package build identity')
        manifests = [name for name in names if PurePosixPath(name).name == 'SHA256SUMS']
        if not manifests:
            raise ValueError('Package has no checksum manifest')
        checked = 0
        for name in manifests:
            if names[name].file_size > 1048576:
                raise ValueError('Checksum manifest exceeds its byte boundary')
            lines = archive.read(names[name]).decode('utf-8').splitlines()
            if not lines or len(lines) > 10000:
                raise ValueError('Invalid checksum manifest')
            for line in lines:
                if not line.strip():
                    continue
                match = re.fullmatch(r'([0-9a-fA-F]{64})\s+\*?(.+)', line)
                if not match:
                    raise ValueError('Invalid checksum entry')
                target = relative(str(PurePosixPath(name).parent / relative(match[2])))
                entry = names.get(target)
                if entry is None or entry.file_size > 512 * 1024**2:
                    raise ValueError('Missing or oversized package file')
                with archive.open(entry) as stream:
                    if digest(stream) != match[1].lower():
                        raise ValueError('Package checksum mismatch')
                checked += 1
        return {'metadata': identity, 'archive_sha256': archive_sha, 'checked_files': checked}


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('archive', type=Path)
    args = parser.parse_args()
    print(json.dumps(verify(args.archive)))
