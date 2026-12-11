"""Reject project documentation/private artifacts in the published Git tree."""
from pathlib import PurePosixPath
import subprocess

paths = subprocess.check_output(['git', 'ls-files', '-z']).decode('utf-8').split('\0')
documents = {'.md', '.markdown', '.rst', '.adoc', '.asciidoc', '.pdf', '.doc', '.docx', '.odt', '.rtf', '.tex', '.epub', '.ppt', '.pptx', '.odp', '.xls', '.xlsx', '.ods', '.pages', '.numbers', '.keynote', '.text', '.org', '.wiki', '.log'}
rejected = []
for name in filter(None, paths):
    path = PurePosixPath(name)
    lower = name.lower()
    if lower.startswith(('licenses/', 'assets/rules/licenses/')) or lower == 'assets/rules/third-party-notices.md':
        continue
    if path.name == 'CMakeLists.txt' or path.name.startswith('requirements') and path.suffix == '.txt':
        continue
    suffix = path.suffix.lower()
    if (suffix in documents | {'.txt', '.mmdb', '.db', '.sqlite', '.sqlite3', '.pcap', '.pcapng'}
            or suffix.startswith(('.db-', '.sqlite-', '.sqlite3-'))
            or lower.startswith(('target/', 'dist/', 'template/', '_manual-delete-build-tools-'))
            or path.name.lower().startswith('readme')
            or any(part.lower() in {'docs', 'doc', 'reports', 'screenshots', '.local'} for part in path.parts)):
        rejected.append(name)
if rejected:
    raise SystemExit('Keep these files local and untracked:\n' + '\n'.join(rejected))
print('Publication check passed: source/assets and required licenses only; no project documents.')
