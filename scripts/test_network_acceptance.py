"""Negative acceptance tests: empty, stale and loopback evidence cannot pass."""
import hashlib
import json
import tempfile
import unittest
from pathlib import Path
from network_acceptance import ROOT, cases, verify
from protocol_catalog import PROTOCOLS


class AcceptanceTests(unittest.TestCase):
    def test_missing_stale_and_misclassified_evidence(self):
        parent = ROOT / ".local/tests"
        parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=parent) as folder:
            directory = Path(folder)
            manifest = {"version": 1, "source_commit": "test", "platform": "windows", "records": []}
            report = verify(manifest, directory, "test")
            self.assertFalse(report["evidence_complete"])
            self.assertEqual(len(report["cases"]), 8 * len(PROTOCOLS) + 11)
            self.assertEqual({case['protocol'] for case in cases().values() if 'protocol' in case}, set(PROTOCOLS))
            with self.assertRaises(ValueError):
                verify(manifest, directory, "new-source")
            key = next(iter(cases()))
            evidence = {"case_id": key, "source_commit": "test", "platform": "windows", "kind": "loopback",
                        "passed": True, "observations": cases()[key]}
            raw = json.dumps(evidence).encode()
            (directory / "case.json").write_bytes(raw)
            manifest["records"] = [{"case_id": key, "artifact": "case.json", "sha256": hashlib.sha256(raw).hexdigest()}]
            self.assertEqual(verify(manifest, directory, "test")["cases"][0]["status"], "invalid_evidence")
            evidence["kind"] = "real_network"
            raw = json.dumps(evidence).encode()
            (directory / "case.json").write_bytes(raw)
            self.assertEqual(verify(manifest, directory, "test")["cases"][0]["status"], "invalid_evidence")
            manifest["records"][0]["sha256"] = hashlib.sha256(raw).hexdigest()
            self.assertEqual(verify(manifest, directory, "test")["cases"][0]["status"], "evidence_complete")
            self.assertFalse(verify(manifest, directory, "test")["evidence_complete"])
            manifest["records"][0]["artifact"] = "../case.json"
            self.assertEqual(verify(manifest, directory, "test")["cases"][0]["status"], "invalid_evidence")


if __name__ == "__main__":
    unittest.main()
