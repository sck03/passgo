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
import publish_release
import package_luci

ROOT = Path(__file__).resolve().parents[1]

class BuildVersionTest(unittest.TestCase):
    def test_vps_update_query_is_read_only_and_uses_highest_stable_build(self):
        import shutil
        shell = shutil.which('bash')
        if not shell or (os.name == 'nt' and 'system32' in shell.lower()):
            self.skipTest('native bash required')
        def release(n, **flags):
            return dict(dict(draft=False, prerelease=False,
                             tag_name=f'vps-v0.2.0-r{n:06}-2027-01-02-aabc1234'), **flags)
        # Use the full installer with only discovery mocked. No privileges,
        # package manager, public network or release download are required.
        driver = r'''
uname() { if [[ $1 == -s ]]; then echo Linux; else echo x86_64; fi; }
python3() { python "$@"; }
curl() {
    local arg page=''
    for arg in "$@"; do
        case "$arg" in
            'https://api.github.com/repos/sck03/passgo/releases?per_page=20&page='[12])
                page=${arg##*=} ;;
            https://*) return 1 ;;
        esac
    done
    [[ -n $page ]] && cp "$page.json" "${!#}"
}
source ./install-vps.sh "$@"
'''
        with tempfile.TemporaryDirectory() as dest:
            folder = Path(dest)
            script = (ROOT / 'scripts/install-vps.sh').read_text(encoding='utf-8')
            (folder / 'install-vps.sh').write_text(script, newline='\n', encoding='utf-8')
            (folder / '1.json').write_text(json.dumps([release(1)] * 17 + [
                release(25), release(1000, draft=True), release(999, prerelease=True)]))
            def run(*args):
                return subprocess.run([shell, '--noprofile', '--norc', '-c', driver,
                                       'check', '--check-update', *args], cwd=folder,
                                      capture_output=True, text=True, timeout=15)
            (folder / '2.json').write_text(json.dumps([release(100), release(30)]))
            before = set(folder.iterdir())
            result = run()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout.strip(), release(100)['tag_name'])
            self.assertEqual(set(folder.iterdir()), before)
            self.assertNotEqual(run('--version', release(25)['tag_name']).returncode, 0)
            (folder / '2.json').write_text('invalid page')
            self.assertNotEqual(run().returncode, 0)
            (folder / '1.json').write_text(json.dumps([release(300, prerelease=True)]))
            self.assertNotEqual(run().returncode, 0)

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

    def test_release_tags_sort_in_revision_order_across_digit_boundaries(self):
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
            for platform in ('openwrt', 'vps'):
                stable = build_version.release_metadata(identity, platform)
                label = build_version.PLATFORMS[platform]
                self.assertEqual(f'PassGo 0.2.0-r{build} · {label}', stable['PASSGO_RELEASE_TITLE'])
                self.assertEqual(platform + '-' + identity['PASSGO_ARTIFACT'], stable['PASSGO_RELEASE_TAG'])
            tags.append(identity['PASSGO_ARTIFACT'])
        self.assertEqual(tags[::-1], sorted(tags, reverse=True))

    def test_previews_never_claim_a_stable_tag(self):
        version = {'PASSGO_PACKAGE': '0.2.0-r123', 'PASSGO_ARTIFACT': 'v0.2.0-r000123-2026-12-19-00000000'}
        tags = set()
        for platform, label in build_version.PLATFORMS.items():
            preview = build_version.release_metadata(version, platform, preview=True)
            tag = preview['PASSGO_RELEASE_TAG']
            self.assertEqual(f'preview-{platform}-' + version['PASSGO_ARTIFACT'], tag)
            self.assertEqual(f'PassGo 0.2.0-r123 · {label} · Preview', preview['PASSGO_RELEASE_TITLE'])
            self.assertNotIn(tag, tags)
            tags.add(tag)

    def test_stable_promotion_checks_files_and_latest_without_touching_other_drafts(self):
        version = {'PASSGO_PACKAGE': '0.2.0-r123', 'PASSGO_ARTIFACT': 'v0.2.0-r000123-2026-12-19-00000000',
                   'PASSGO_COMMIT': '0' * 40}
        current = {'object': {'sha': version['PASSGO_COMMIT']}}
        other = {'id': 1, 'tag_name': 'old', 'draft': True}
        results = {'git/ref/heads/main': current}
        packages, drafts, public = {}, {}, {}
        for index, platform in enumerate(('openwrt', 'vps'), 2):
            meta = build_version.release_metadata(version, platform)
            path = ROOT / f'scripts/install-{platform}.sh'
            packages[platform] = {path.name: path}
            item = {'state': 'uploaded', 'name': path.name, 'size': path.stat().st_size,
                    'digest': 'sha256:' + publish_release.sha(path)}
            release = {'id': index, 'tag_name': meta['PASSGO_RELEASE_TAG'], 'name': meta['PASSGO_RELEASE_TITLE'],
                       'draft': True, 'prerelease': False, 'target_commitish': version['PASSGO_COMMIT'],
                       'assets': [item], 'body': ''}
            drafts[platform] = release
            public[platform] = dict(release, draft=False)
            results['git/ref/tags/' + release['tag_name']] = current
            results[f'releases/{index}'] = public[platform]
        results['releases/latest'] = public['vps']
        results['releases?per_page=100'] = [other, *public.values()]
        with patch.object(publish_release, 'git', side_effect=lambda *args: {
                'branch': 'main', 'status': '', 'rev-parse': version['PASSGO_COMMIT']}[args[0]]), \
             patch.object(publish_release, 'api', side_effect=results.__getitem__), \
             patch.object(publish_release, 'gh') as gh, patch('builtins.print') as output:
            gh.return_value = json.dumps([[other], list(drafts.values())])
            self.assertEqual(public, publish_release.publish(version, packages, 'publish'))
            self.assertIn('1 other drafts', output.call_args.args[0])
            self.assertEqual(gh.call_count, 3)
            for call, platform in zip(gh.call_args_list[1:], drafts):
                self.assertEqual(call.args[:3], ('release', 'edit', drafts[platform]['tag_name']))
                self.assertIn('--latest=' + ('true' if platform == 'vps' else 'false'), call.args)
            gh.reset_mock()
            with self.assertRaisesRegex(SystemExit, 'still a draft'):
                publish_release.publish(version, packages, 'check')
            self.assertEqual(gh.call_count, 1)
            gh.reset_mock()
            gh.return_value = json.dumps([[public['openwrt'], drafts['vps']]])
            self.assertEqual(public, publish_release.publish(version, packages, 'publish'))
            self.assertEqual(gh.call_count, 2)
            self.assertIn('--latest=true', gh.call_args.args)
            gh.reset_mock()
            damaged = dict(drafts['vps'], assets=[dict(drafts['vps']['assets'][0], digest='sha256:' + '0' * 64)])
            gh.return_value = json.dumps([[drafts['openwrt'], damaged]])
            with self.assertRaisesRegex(SystemExit, 'asset mismatch'):
                publish_release.publish(version, packages, 'publish')
            self.assertEqual(gh.call_count, 1)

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
            if platform in {'openwrt', 'vps'}:
                self.assertIn('--github --preview ' + platform, workflow)
                self.assertIn('--prerelease --latest=false', workflow)
                self.assertIn('gh release create "$PASSGO_RELEASE_TAG"', workflow)
                self.assertIn('--title "$PASSGO_RELEASE_TITLE"', workflow)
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
