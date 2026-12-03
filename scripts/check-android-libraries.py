"""Verify APK native dependencies are relocatable before device acceptance."""
import pathlib
import re
import subprocess
import sys
import tempfile
import zipfile

root = pathlib.Path(__file__).resolve().parents[1]
reader, folder = sys.argv[1], pathlib.Path(sys.argv[2])
archives = sorted(folder.glob('*.apk'))
if not archives:
    raise SystemExit('No Android APK to verify')
for archive in archives:
    with zipfile.ZipFile(archive) as apk, tempfile.TemporaryDirectory(dir=root / '.local/tmp') as temporary:
        libraries = [name for name in apk.namelist() if name.startswith('lib/') and name.endswith('.so')]
        if not libraries:
            raise SystemExit('APK contains no native libraries')
        for name in libraries:
            path = pathlib.Path(temporary) / pathlib.PurePosixPath(name).name
            path.write_bytes(apk.read(name))
            dynamic = subprocess.check_output([reader, '--dynamic', str(path)], text=True)
            dependencies = re.findall(r'NEEDED.*?\[(.*?)\]', dynamic)
            if any('/' in dependency or '\\' in dependency for dependency in dependencies):
                raise SystemExit('APK native dependency contains a build-machine path')
            if name.endswith('/libpassgo_android.so') and 'libpassgo_platform.so' not in dependencies:
                raise SystemExit('JNI bridge does not reference the packaged core')
            if name.endswith('/libpassgo_platform.so') and not re.search(r'SONAME.*?\[libpassgo_platform.so\]', dynamic):
                raise SystemExit('Rust core is missing its portable SONAME')
    print(archive.name + ': native dependency names verified')
