"""Verify and separately publish matching OpenWrt and VPS builds from clean main."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import tarfile

from build_version import ROOT, git, identity, release_metadata

REPO = 'sck03/passgo'


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def sha(path):
    with path.open('rb') as data:
        return hashlib.file_digest(data, 'sha256').hexdigest()


def bundles(version, openwrt, vps):
    apks = {f'passgo-{version["PASSGO_PACKAGE"]}-{arch}.apk'
            for arch in ('aarch64', 'aarch64_generic', 'arm_cortex-a7_neon-vfpv4', 'x86_64')}
    files = {}
    for directory in (openwrt, vps):
        for path in directory.iterdir():
            require(path.is_file() and not path.is_symlink() and path.name not in files,
                    f'Unexpected or duplicate entry: {path.name}')
            files[path.name] = path
    archives = {f'passgo-vps-{arch}.tar.gz': arch for arch in ('aarch64', 'x86_64')}
    expected = apks | set(archives) | {name + '.sha256' for name in archives} | {'SHA256SUMS', 'install-openwrt.sh'}
    require(set(files) == expected, 'Expected only the ten OpenWrt and VPS assets')
    require(sha(files['install-openwrt.sh']) == sha(ROOT / 'scripts/install-openwrt.sh'), 'OpenWrt installer mismatch')
    manifests = {'SHA256SUMS': apks, **{name + '.sha256': {name} for name in archives}}
    for manifest, names in manifests.items():
        lines = files[manifest].read_bytes().splitlines(keepends=True)
        checksums = [f'{sha(files[name])}  {name}\n'.encode() for name in names]
        require(sorted(lines) == sorted(checksums), f'Checksum mismatch: {manifest}')
    for name, arch in archives.items():
        with tarfile.open(files[name], 'r:gz') as archive:
            info = archive.getmember('BUILD.json')
            require(info.isfile() and info.size <= 16384, f'Invalid manifest: {name}')
            meta = json.load(archive.extractfile(info))
            require(meta['commit'] == version['PASSGO_COMMIT'] and meta['arch'] == arch
                    and meta['label'] == version['PASSGO_LABEL'], f'Wrong source or architecture: {name}')
    return {'openwrt': {name: files[name] for name in sorted(apks | {'install-openwrt.sh', 'SHA256SUMS'})},
            'vps': {name: files[name] for name in sorted(files) if name.startswith('passgo-vps-')}}


def gh(*args):
    return subprocess.check_output(['gh', *args], cwd=ROOT, encoding='utf-8').strip()


def api(path):
    return json.loads(gh('api', f'repos/{REPO}/{path}'))


def check_release(release, version, platform, files):
    meta = release_metadata(version, platform)
    require(release['tag_name'] == meta['PASSGO_RELEASE_TAG'] and release['name'] == meta['PASSGO_RELEASE_TITLE']
            and release['target_commitish'] == version['PASSGO_COMMIT'] and not release['prerelease']
            and not release['body'], 'Release metadata mismatch')
    assets = release['assets']
    require(len(assets) == len(files) and {a['name'] for a in assets} == set(files), 'Unexpected release assets')
    for asset in assets:
        path = files[asset['name']]
        require(asset['state'] == 'uploaded' and asset['size'] == path.stat().st_size
                and asset['digest'] == 'sha256:' + sha(path), f'Uploaded asset mismatch: {path.name}')


def stage(version, platform, files, releases, action):
    commit = version['PASSGO_COMMIT']
    meta = release_metadata(version, platform)
    tag = meta['PASSGO_RELEASE_TAG']
    matches = [r for r in releases if r['tag_name'] == tag]
    if action == 'draft' and not matches:
        require(not git('ls-remote', '--tags', f'https://github.com/{REPO}.git', 'refs/tags/' + tag),
                'An existing tag must not be reused')
        gh('release', 'create', tag, '--repo', REPO, '--draft', '--target', commit,
           '--title', meta['PASSGO_RELEASE_TITLE'], '--notes', '', *map(str, files.values()))
        release_id = gh('release', 'view', tag, '--repo', REPO, '--json', 'databaseId', '--jq', '.databaseId')
        matches = [api('releases/' + release_id)]
    require(len(matches) == 1, 'Expected one matching release. Stage it with --draft first.')
    release = matches[0]
    check_release(release, version, platform, files)
    require(action != 'check' or not release['draft'], f'{tag} is still a draft')
    if not release['draft']:
        require(api('git/ref/tags/' + tag)['object']['sha'] == commit, 'Published tag mismatch')
    return release


def publish(version, packages, action):
    commit = version['PASSGO_COMMIT']
    require(git('branch', '--show-current') == 'main' and not git('status', '--porcelain')
            and git('rev-parse', 'HEAD') == commit, 'Use a clean main checkout')
    require(api('git/ref/heads/main')['object']['sha'] == commit, 'A newer main exists')
    pages = json.loads(gh('api', '--paginate', '--slurp', f'repos/{REPO}/releases?per_page=100'))
    releases = [release for page in pages for release in page]
    platforms = ('openwrt', 'vps')
    tags = {release_metadata(version, name)['PASSGO_RELEASE_TAG'] for name in platforms}
    drafts = sum(r['draft'] and r['tag_name'] not in tags for r in releases)
    if drafts:
        print(f'Warning: {drafts} other drafts can precede public releases in the maintainer view.')
    # Verify both uploads before making either visible. A retry can finish a
    # partially published pair without replacing an already public release.
    pair = {name: stage(version, name, packages[name], releases, action) for name in platforms}
    if action == 'draft':
        return pair
    for platform, release in pair.items():
        if release['draft']:
            require(action == 'publish', 'Explicit promotion required')
            require(api('git/ref/heads/main')['object']['sha'] == commit, 'A newer main exists')
            tag = release['tag_name']
            gh('release', 'edit', tag, '--repo', REPO, '--draft=false', '--prerelease=false',
               '--latest=' + ('true' if platform == 'vps' else 'false'))
            release = api('releases/' + str(release['id']))
            check_release(release, version, platform, packages[platform])
            require(not release['draft'], 'Release is still a draft')
            require(api('git/ref/tags/' + tag)['object']['sha'] == commit, 'Published tag mismatch')
            pair[platform] = release
    require(api('releases/latest')['id'] == pair['vps']['id'], 'Latest release mismatch')
    public = [r for r in api('releases?per_page=100') if not r['draft'] and not r['prerelease']]
    for platform, release in pair.items():
        first = next((r for r in public if r['tag_name'].startswith(platform + '-v')), None)
        require(first and first['id'] == release['id'], f'Check {platform} release ordering')
    return pair


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('openwrt', type=Path)
    parser.add_argument('vps', type=Path)
    actions = parser.add_mutually_exclusive_group()
    for action in ('draft', 'publish', 'check'):
        actions.add_argument('--' + action, dest='action', action='store_const', const=action)
    args = parser.parse_args()
    version = identity()
    packages = bundles(version, args.openwrt.resolve(), args.vps.resolve())
    for platform, files in packages.items():
        print(release_metadata(version, platform)['PASSGO_RELEASE_TITLE'], len(files), 'verified files')
    if args.action:
        for release in publish(version, packages, args.action).values():
            print(release['html_url'])
