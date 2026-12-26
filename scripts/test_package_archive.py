"""Failure guards for bounded, non-extracting package verification."""
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
import zipfile
from verify_package_archive import verify

ROOT = Path(__file__).resolve().parents[1]


class ArchiveTests(unittest.TestCase):
    def test_valid_package_and_tampered_or_escaping_entries(self):
        parent = ROOT / '.local/tests'
        parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='archive-', dir=parent) as directory:
            path = Path(directory) / 'artifact.zip'
            for target, body, valid in [('program', b'program', True), ('program', b'tampered', False), ('../program', b'program', False)]:
                with zipfile.ZipFile(path, 'w') as archive:
                    archive.writestr('BUILD.json', json.dumps({'commit': 'a'*40, 'build': 1}))
                    archive.writestr(target, body)
                    archive.writestr('SHA256SUMS', hashlib.sha256(b'program').hexdigest()+'  '+target+'\n')
                if valid:
                    self.assertEqual(verify(path)['checked_files'], 1)
                else:
                    with self.assertRaises(ValueError): verify(path)
            with zipfile.ZipFile(path, 'w') as archive:
                archive.writestr('BUILD.json', json.dumps({'commit': 'a'*40, 'build': 1}))
            with self.assertRaises(ValueError): verify(path)


if __name__ == '__main__':
    unittest.main()
