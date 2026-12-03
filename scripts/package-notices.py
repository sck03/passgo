"""Copy required licensing into build artifacts, without project design documents."""
import shutil
import sys
from pathlib import Path

root = Path(__file__).resolve().parents[1]
destination = Path(sys.argv[1]).resolve()
destination.mkdir(parents=True, exist_ok=True)
shutil.copytree(root / 'licenses', destination / 'licenses', dirs_exist_ok=True)
for name in ('LICENSE-MIT', 'LICENSE-APACHE'):
    shutil.copy2(root / name, destination / name)
