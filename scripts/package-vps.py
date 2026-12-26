"""Produce a bounded, self-verifying VPS runtime package without project docs."""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
from build_version import identity

ROOT = Path(__file__).resolve().parents[1]

binary, arch, output = Path(sys.argv[1]), sys.argv[2], Path(sys.argv[3])
if arch not in ("x86_64", "aarch64"):
    raise SystemExit("Unsupported architecture")
output.mkdir(parents=True, exist_ok=True)
staging = output / "package"
staging.mkdir()  # A reused output must not accidentally include stale files.
shutil.copy2(binary, staging / "passgo")
(staging / "vps").mkdir()
for path in (ROOT / "scripts/vps").iterdir():
    if path.suffix in (".service", ".sh"):
            (staging / "vps" / path.name).write_bytes(path.read_bytes().replace(b"\r\n", b"\n"))
(staging / "install-vps.sh").write_bytes((ROOT / "scripts/install-vps.sh").read_bytes().replace(b"\r\n", b"\n"))
subprocess.run([sys.executable, str(ROOT / "scripts/package-notices.py"), str(staging)], check=True)
version = identity()
commit = version['PASSGO_COMMIT']
(staging / "BUILD.json").write_text(json.dumps({"schema": 1, "commit": commit, "arch": arch,
    "version": version['PASSGO_VERSION'], "build": int(version['PASSGO_BUILD']),
    "date": version['PASSGO_DATE'], "label": version['PASSGO_LABEL']}) + "\n", encoding="utf-8", newline="\n")
entries = []
for path in sorted(staging.rglob("*")):
    if path.is_file():
        entries.append(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.relative_to(staging).as_posix()}\n")
(staging / "SHA256SUMS").write_text("".join(entries), encoding="ascii", newline="\n")
archive = output / f"passgo-vps-{arch}.tar.gz"
with tarfile.open(archive, "w:gz") as tar:
    for path in sorted(staging.rglob("*")):
        if path.is_file():
            item = tar.gettarinfo(str(path), path.relative_to(staging).as_posix())
            item.uid = item.gid = 0
            item.uname = item.gname = ""
            item.mode = 0o755 if path.name == "passgo" else 0o644
            with path.open("rb") as source:
                tar.addfile(item, source)
checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
archive.with_suffix(archive.suffix + ".sha256").write_text(f"{checksum}  {archive.name}\n", encoding="ascii", newline="\n")
print(f"{archive.name}: {archive.stat().st_size} bytes; source {commit}")
