"""Installer verification failures without OpenWrt, root or package/network mutations."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT=Path(__file__).resolve().parents[1]


def run_shell(name, *args):
    shell = shutil.which(name)
    if os.name == 'nt':
        git = shutil.which('git')
        roots = [ROOT / '.local/tools/git']
        if git:
            roots.append(Path(git).parent.parent)
        choices = [root / 'usr/bin' / (name + '.exe') for root in roots]
        shell = next((path for path in choices if path.is_file()), shell)
    if not shell:
        raise RuntimeError(f'Installer verification requires {name}')
    env = os.environ.copy()
    if os.name == 'nt':
        env['PATH'] = str(Path(shell).parent) + os.pathsep + env['PATH']
    return subprocess.run([str(shell), *args], capture_output=True, text=True, env=env)


class ReleaseSelection(unittest.TestCase):
    old = 'v0.2.0-r99-2026-12-29-27a2b0f3'
    new = 'v0.2.0-r000183-2026-12-29-abcdef12'

    def resolve(self, platform, releases, explicit='', draft=False, preview=False):
        script = (ROOT / f'scripts/install-{platform}.sh').read_text(encoding='utf-8')
        self.assertIn('tag=$(release_tag "$tag")', script)
        start = script.index('release_tag() {')
        function = script[start:script.index('\n}', start) + 2]
        # Exercise the native version selection without installing anything.
        # Feed the OpenWrt jsonfilter interface the same pages as the VPS.
        mock = """set -eu
work=$1
releases=https://api.github.com/repos/sck03/passgo/releases
python3() { "$python" "$@"; }
python=$3
fetch() {
    case "$1" in
        "$releases?per_page=20&page="*) page=${1##*=}; cp "$work/page-$page" "$2" ;;
        "$releases/tags/"*) printf '%s' "${1##*/}" > "$2" ;;
        *) return 2 ;;
    esac
}
jsonfilter() {
    case "$4" in
        @.draft) cat "$work/draft" ;;
        @.prerelease) cat "$work/preview" ;;
        @.tag_name) cat "$work/release.json" ;;
        '@[@.draft=false && @.prerelease=false].tag_name') cat "$work/tags-$page" ;;
        '@[19].id') [ -f "$work/page-$((page+1))" ] ;;
        *) return 2 ;;
    esac
}
"""
        shell = 'sh' if platform == 'openwrt' else 'bash'
        parent = ROOT / '.local/tests'
        parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=parent) as directory:
            root = Path(directory)
            (root / 'draft').write_text(str(draft).lower(), encoding='ascii')
            (root / 'preview').write_text(str(preview).lower(), encoding='ascii')
            for start in range(0, len(releases) + 1, 20):
                page = releases[start:start + 20]
                data = json.dumps(page).encode()
                (root / f'page-{start // 20 + 1}').write_bytes(data)
                tags = [r['tag_name'] for r in page if not r['draft'] and not r['prerelease']]
                (root / f'tags-{start // 20 + 1}').write_bytes(('\n'.join(tags) + '\n').encode())
            return run_shell(shell, '-c', mock + function + '\nrelease_tag "$2"', 'test',
                             root.as_posix(), explicit, Path(os.sys.executable).as_posix())

    @staticmethod
    def release(tag, draft=False, preview=False):
        return {'tag_name': tag, 'draft': draft, 'prerelease': preview}

    def test_stable_platform_pagination_and_revision_order(self):
        for platform, other in (('openwrt', 'vps'), ('vps', 'openwrt')):
            newer = platform + '-' + self.new
            excluded = [self.release(other + '-' + self.new),
                        self.release(newer.replace('183', '184'), draft=True),
                        self.release(newer.replace('183', '185'), preview=True),
                        self.release('preview-' + newer)]
            releases = excluded * 5 + [self.release(platform + '-' + self.old), self.release(newer)]
            result = self.resolve(platform, releases)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout.strip(), newer)
            self.assertNotEqual(self.resolve(platform, excluded).returncode, 0)
            self.assertNotEqual(self.resolve(platform, [], other + '-' + self.new).returncode, 0)
            for version in (self.old, self.new):
                result = self.resolve(platform, [], version)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.strip(), platform + '-' + version)

    def test_recheck_metadata_and_only_allow_explicit_previews(self):
        tag = 'openwrt-' + self.new
        self.assertNotEqual(self.resolve('openwrt', [self.release(tag)], draft=True).returncode, 0)
        self.assertNotEqual(self.resolve('openwrt', [self.release(tag)], preview=True).returncode, 0)
        for platform in ('openwrt', 'vps'):
            preview = 'preview-' + platform + '-' + self.new
            self.assertEqual(self.resolve(platform, [], preview, preview=True).stdout.strip(), preview)
            for invalid in (platform + '-' + self.new + '/extra', platform + '-vbroken'):
                self.assertNotEqual(self.resolve(platform, [self.release(invalid)]).returncode, 0)
                self.assertNotEqual(self.resolve(platform, [], invalid).returncode, 0)

    def test_newest_platform_release_can_follow_an_older_match_on_a_full_page(self):
        for platform in ('openwrt', 'vps'):
            with self.subTest(platform=platform):
                older = self.release(platform + '-' + self.old)
                newest = self.release(platform + '-' + self.new)
                skipped = [self.release('preview-' + str(i), preview=True) for i in range(19)]
                for first, last in ((older, newest), (newest, older)):
                    result = self.resolve(platform, [first, *skipped, last])
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(result.stdout.strip(), newest['tag_name'])


class Verification(unittest.TestCase):
    def setUp(self):
        parent=ROOT/'.local/tests';parent.mkdir(parents=True,exist_ok=True)
        self.temp=tempfile.TemporaryDirectory(dir=parent);self.path=Path(self.temp.name)
        self.name='passgo-0.2.0-r1-aarch64.apk';(self.path/self.name).write_bytes(b'fixture package')
        self.digest=hashlib.sha256((self.path/self.name).read_bytes()).hexdigest()
        self.manifest(f'{self.digest}  {self.name}\n')
    def tearDown(self):self.temp.cleanup()
    def manifest(self,value):(self.path/'SHA256SUMS').write_text(value,encoding='ascii')
    def run_verify(self,arch='aarch64'):
        return run_shell('sh', (ROOT/'scripts/install-openwrt.sh').as_posix(), '--verify-package', self.path.as_posix(), arch)
    def test_valid_package_and_exact_architecture(self):
        result=self.run_verify()
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertNotEqual(self.run_verify('x86_64').returncode,0)
    def test_tampering_and_escape_are_terminal(self):
        self.manifest(f'{"0"*64}  {self.name}\n');self.assertNotEqual(self.run_verify().returncode,0)
        self.manifest(f'{self.digest}  ../{self.name}\n');self.assertNotEqual(self.run_verify().returncode,0)
    def test_duplicate_selection_is_rejected(self):
        other='passgo-0.2.0-r2-aarch64.apk';(self.path/other).write_bytes(b'fixture package')
        self.manifest(f'{self.digest}  {self.name}\n{self.digest}  {other}\n')
        self.assertNotEqual(self.run_verify().returncode,0)
    def test_old_unlisted_apk_does_not_replace_manifest_selection(self):
        (self.path/'passgo-0.2.0-r0-aarch64.apk').write_bytes(b'old rollback package')
        result=self.run_verify()
        self.assertEqual(result.returncode,0,result.stderr)

if __name__=='__main__':unittest.main()
