"""Verify native OpenWrt artifacts and publishable APKs without project documentation."""
import hashlib
import json
from pathlib import Path
import shutil
import sys
from build_version import identity

source,output=map(Path,sys.argv[1:3]);version=identity();output.mkdir(parents=True,exist_ok=True)
archives={}
for bundle in source.iterdir():
    if not bundle.is_dir():raise SystemExit('Unexpected artifact entry')
    meta=json.loads((bundle/'BUILD.json').read_text(encoding='utf-8'))
    if meta['commit']!=version['PASSGO_COMMIT']:raise SystemExit('Source revision mismatch')
    for line in (bundle/'SHA256SUMS').read_text(encoding='ascii').splitlines():
        expected,name=line.split('  ',1);path=(bundle/name).resolve()
        if not path.is_relative_to(bundle.resolve()) or path.is_symlink():raise SystemExit('Unsafe artifact path')
        if hashlib.sha256(path.read_bytes()).hexdigest()!=expected:raise SystemExit('Artifact checksum mismatch')
        if path.suffix=='.apk':
            if path.name in archives:raise SystemExit('Duplicate APK')
            archives[path.name]=(path,expected)
expected_names={f"passgo-{version['PASSGO_PACKAGE']}-{arch}.apk" for arch in ['aarch64','aarch64_generic','x86_64','arm_cortex-a7_neon-vfpv4']}
if set(archives)!=expected_names:raise SystemExit('Expected four supported APK architectures')
manifest=[]
for name,(path,digest) in sorted(archives.items()):
    shutil.copy2(path,output/name);manifest.append(f'{digest}  {name}\n')
(output/'SHA256SUMS').write_text(''.join(manifest),encoding='ascii',newline='\n')
shutil.copy2(Path(__file__).resolve().parent/'install-openwrt.sh',output/'install-openwrt.sh')
print('Verified four APKs and generated the immutable OpenWrt release assets.')
