"""Exercise release identity across Git history, UTC+8 and source mismatches."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
import json
import zipfile
from unittest.mock import patch
import build_version
import package_luci

ROOT = Path(__file__).resolve().parents[1]

class BuildVersionTest(unittest.TestCase):
    def test_luci_upgrade_changes_view_module_and_style_urls(self):
        parent = ROOT / '.local/tests'
        parent.mkdir(parents=True, exist_ok=True)
        source_menu = json.loads((package_luci.SOURCE / 'menu.json').read_text(encoding='utf-8'))
        with tempfile.TemporaryDirectory(dir=parent) as directory:
            old = None
            for letter in 'ab':
                root = Path(directory) / letter
                package_luci.stage(root, letter * 40)
                menu = json.loads((root / 'usr/share/luci/menu.d/luci-app-passgo.json').read_text(encoding='utf-8'))
                namespace = 'passgo_' + letter * 12
                assets = root / 'www/luci-static/resources'
                self.assertEqual(menu.keys(), source_menu.keys())
                for url, page in menu.items():
                    action = page['action']
                    original = source_menu[url]['action']
                    self.assertEqual(action['type'], original['type'])
                    if action['type'] == 'view':
                        # A nested route such as maintenance/status loads the maintenance view.
                        self.assertRegex(original['path'], r'^passgo/[^/]+$')
                        self.assertEqual(action['path'], namespace + '/' + original['path'].removeprefix('passgo/'))
                        view = assets / 'view' / (action['path'] + '.js')
                        self.assertIn(f'require {namespace}.passgo as pg', view.read_text(encoding='utf-8'))
                self.assertNotEqual(old, menu)
                old = menu
                common = (assets / namespace / 'passgo.js').read_text(encoding='utf-8')
                self.assertIn(f"resource('{namespace}/passgo.css')", common)
                self.assertTrue((assets / namespace / 'passgo.css').is_file())
                for name in ['passgo_editor', 'passgo_checks']:
                    source = (assets / namespace / (name + '.js')).read_text(encoding='utf-8')
                    self.assertIn(f'require {namespace}.passgo as pg', source)

    def test_draft_tags_sort_in_revision_order_across_digit_boundaries(self):
        tags = []
        for build in (9, 10, 99, 100, 103):
            values = {
                ('show', '-s', '--format=%H %ct', 'HEAD'): 'a' * 40 + ' 1797772800',
                ('rev-parse', '--is-shallow-repository'): 'false',
                ('rev-list', '--first-parent', '--count', 'HEAD'): str(build),
                ('status', '--porcelain'): '',
            }
            with patch.object(build_version, 'git', side_effect=lambda *args: values[args]), \
                    patch.object(build_version.os, 'environ', {**os.environ, 'GITHUB_ACTIONS': 'false'}):
                identity = build_version.identity()
            self.assertEqual(f'0.2.0-r{build}', identity['PASSGO_PACKAGE'])
            tags.append(identity['PASSGO_ARTIFACT'])
        self.assertEqual(tags[::-1], sorted(tags, reverse=True))

    def test_standalone_build_workflows(self):
        workflows = ROOT / '.github/workflows'
        targets = {'windows', 'linux', 'macos', 'ios', 'android', 'openwrt', 'vps'}
        platforms = set()
        for source in workflows.glob('build*.yml'):
            platform = source.stem.removeprefix('build-')
            platforms.add(platform)
            workflow = source.read_text(encoding='utf-8')
            self.assertIn('  workflow_dispatch:', workflow)
            self.assertNotIn('workflow_call:', workflow)
            self.assertNotIn('  push:', workflow)
            self.assertNotIn('uses: ./.github/workflows/', workflow)
            script = f'scripts/build-{platform}.' + ('ps1' if platform == 'windows' else 'sh')
            self.assertIn(script, workflow)
            for other in targets - {platform}:
                self.assertNotIn(f'scripts/build-{other}.', workflow)
            self.assertTrue((ROOT / script).is_file())
            self.assertIn("inputs.publish && github.ref == 'refs/heads/main'", workflow)
        self.assertEqual(targets, platforms)

    def test_release_bundles_verify_content_and_exact_source(self):
        parent = ROOT / '.local/tests'
        parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=parent) as directory:
            root = Path(directory)
            source = root / 'source'
            source.mkdir()
            version = build_version.identity()
            bundle = source / f'linux-x86_64-{version["PASSGO_ARTIFACT"]}'
            bundle.mkdir()
            payload = bundle / 'program'
            payload.write_bytes(b'fixture')
            manifest = bundle / 'BUILD.json'
            manifest.write_text(json.dumps({'commit': version['PASSGO_COMMIT'], 'artifact': version['PASSGO_ARTIFACT']}), encoding='utf-8')
            subprocess.run([os.sys.executable, str(ROOT / 'scripts/package-checksums.py'), str(bundle)], check=True)
            command = [os.sys.executable, str(ROOT / 'scripts/package_release.py'), '--platform', 'linux', str(source)]
            success = subprocess.run(command + [str(root / 'output')], capture_output=True, text=True)
            self.assertEqual(0, success.returncode, success.stderr)
            archives = list((root / 'output').glob('*.zip'))
            self.assertEqual(1, len(archives))
            with zipfile.ZipFile(archives[0]) as archive:
                self.assertEqual(b'fixture', archive.read('program'))
            other = source / f'android-debug-apks-{version["PASSGO_ARTIFACT"]}'
            other.mkdir()
            self.assertNotEqual(0, subprocess.run(command + [str(root / 'mixed')], capture_output=True).returncode)
            other.rmdir()
            untracked = bundle / 'extra'
            untracked.write_bytes(b'not in manifest')
            self.assertNotEqual(0, subprocess.run(command + [str(root / 'untracked')], capture_output=True).returncode)
            untracked.unlink()
            payload.write_bytes(b'tampered')
            failed = subprocess.run(command + [str(root / 'tampered')], capture_output=True, text=True)
            self.assertNotEqual(0, failed.returncode)
            self.assertIn('checksum mismatch', failed.stderr)
            payload.write_bytes(b'fixture')
            (bundle / 'BUILD.json').write_text(json.dumps({'commit': '0'*40, 'artifact': version['PASSGO_ARTIFACT']}), encoding='utf-8')
            failed = subprocess.run(command + [str(root / 'wrong-source')], capture_output=True, text=True)
            self.assertNotEqual(0, failed.returncode)
            self.assertIn('source mismatch', failed.stderr)

    def test_commit_identity_is_stable_and_dirty_or_shallow_sources_fail_ci(self):
        parent = ROOT / '.local/tests'
        parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=parent) as directory:
            root = Path(directory)
            def git(*args):
                return subprocess.check_output(['git', '-C', str(root), *args], text=True).strip()
            git('init', '-q')
            git('config', 'user.email', 'fixture@example.invalid')
            git('config', 'user.name', 'Fixture')
            (root / 'Cargo.toml').write_text('[workspace.package]\nversion = "0.2.0"\n', encoding='utf-8')
            git('add', 'Cargo.toml')
            subprocess.run(['git', '-C', str(root), 'commit', '-qm', 'fixture'], check=True,
                env={**os.environ, 'GIT_AUTHOR_DATE': '2026-12-16T20:00:00Z', 'GIT_COMMITTER_DATE': '2026-12-16T20:00:00Z'})
            commit = git('rev-parse', 'HEAD')
            with patch.object(build_version, 'ROOT', root), patch.object(build_version.os, 'environ', {**os.environ, 'GITHUB_ACTIONS': 'true', 'GITHUB_SHA': commit}):
                first = build_version.identity()
                self.assertEqual(first, build_version.identity())
                self.assertEqual('2026-12-17', first['PASSGO_DATE'])
                self.assertEqual('0.2.0-r1', first['PASSGO_PACKAGE'])
                with patch.object(build_version.os, 'environ', {**os.environ, 'GITHUB_SHA': '0' * 40}):
                    with self.assertRaises(SystemExit):
                        build_version.identity()
                (root / 'Cargo.toml').write_text('[workspace.package]\nversion = "0.3.0"\n', encoding='utf-8')
                with self.assertRaises(SystemExit):
                    build_version.identity()
                with patch.object(build_version.os, 'environ', {**os.environ, 'GITHUB_ACTIONS': 'false'}):
                    self.assertIn('-dev', build_version.identity()['PASSGO_LABEL'])
                git('checkout', '--', 'Cargo.toml')
                (root / '.git/shallow').write_text(commit + '\n', encoding='ascii')
                with self.assertRaises(SystemExit):
                    build_version.identity()

if __name__ == '__main__':
    unittest.main()
