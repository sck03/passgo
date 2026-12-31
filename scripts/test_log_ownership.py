"""Real Linux permission regressions for privileged maintenance of owned logs."""
import argparse
import json
import os
from pathlib import Path
import stat
import shutil
import subprocess
import sys
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
CORE = None


class Ownership(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        import pwd

        account = pwd.getpwnam("nobody")
        cls.uid, cls.gid = account.pw_uid, account.pw_gid
        if cls.uid == 0:
            raise RuntimeError("The isolated test account must be unprivileged")
        tests = ROOT / ".local/tests"
        tests.mkdir(parents=True, exist_ok=True)
        if not tests.resolve().is_relative_to(ROOT.resolve()) or tests.is_symlink():
            raise RuntimeError("The test directory must remain inside the workspace")
        cls.temporary = tempfile.TemporaryDirectory(prefix="log-ownership-", dir=tests)
        cls.base = Path(cls.temporary.name).resolve() / "fixture"
        cls.base.mkdir(mode=0o711)
        if not cls.base.is_relative_to(tests.resolve()) or cls.base.is_symlink():
            raise RuntimeError("Ownership fixture escaped the workspace")
        # Leave the temporary ancestor private. A child enters its own working
        # directory before dropping privileges and inherits the log directory
        # descriptor; it need not traverse a private runner home or workspace.
        # Keep the exact executable copy root-owned and outside writable dirs.
        os.chmod(cls.base, 0o711)
        cls.core = cls.base / "core"
        shutil.copyfile(CORE, cls.core)
        os.chmod(cls.core, 0o755)

    @classmethod
    def tearDownClass(cls):
        if not cls.base.resolve().is_relative_to((ROOT / ".local/tests").resolve()):
            raise RuntimeError("Ownership cleanup escaped the workspace")
        cls.temporary.cleanup()

    def directory(self, name):
        base = self.base / name
        store = base / "server"
        store.mkdir(parents=True, mode=0o700)
        for path in (base, store):
            os.chown(path, self.uid, self.gid)
            os.chmod(path, 0o700)
        return base, store

    def private(self, path, data):
        path.write_bytes(data)
        os.chown(path, self.uid, self.gid)
        os.chmod(path, 0o600)

    def seed(self, store, lock=True):
        self.private(store / ".owner", b"PASSGO_LOGS_1 server\n")
        if lock:
            self.private(store / ".lock", b"")
        status = dict(expired=0, evicted=0, invalid=0, dropped=0, write_failed=0, last_cleanup=None)
        self.private(store / ".status", json.dumps(status).encode())
        record = dict(utc=int(time.time()), boot="ownership-fixture", uptime_ms=0,
                      level="info", message="preserved service record", pid=1)
        self.private(store / ("seg-" + "1" * 32 + ".jsonl"), (json.dumps(record) + "\n").encode())

    def logs(self, base, action, service=False, subdirectory=None):
        identity = dict(user=self.uid, group=self.gid, extra_groups=[]) if service else {}
        descriptor = os.open(base, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
        try:
            directory = f"/proc/self/fd/{descriptor}"
            if subdirectory is not None:
                directory += "/" + subdirectory
            return subprocess.run(["../core", "logs", "--role", "server", "--directory", directory, action],
                                  cwd=base, capture_output=True, text=True, timeout=20,
                                  pass_fds=(descriptor,), **identity)
        finally:
            os.close(descriptor)

    def readable(self, base):
        result = self.logs(base, "read", service=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        output = json.loads(result.stdout)
        self.assertTrue(output["ok"])
        self.assertGreater(output["used_bytes"], 0)
        self.assertTrue(output["text"])

    def owned_files(self, store):
        for path in store.iterdir():
            self.assertFalse(path.is_symlink())
            info = path.stat()
            self.assertEqual((info.st_uid, info.st_gid), (self.uid, self.gid), path.name)
            self.assertEqual(stat.S_IMODE(info.st_mode), 0o600, path.name)

    def test_manual_prune_preserves_service_files_and_records(self):
        base, store = self.directory("manual")
        self.seed(store)
        result = self.logs(base, "prune")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.owned_files(store)
        self.readable(base)
        self.assertIn("preserved service record", json.loads(self.logs(base, "read", service=True).stdout)["text"])

    def test_missing_lock_is_created_for_the_service(self):
        base, store = self.directory("lock")
        self.seed(store, lock=False)
        result = self.logs(base, "prune")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.owned_files(store)
        self.readable(base)

    def test_startup_writer_uses_the_existing_directory_owner(self):
        base, store = self.directory("writer")
        environment = os.environ.copy()
        environment["PASSGO_LOG_DIRECTORY"] = str(base)
        result = subprocess.run([str(self.core), "server", "--config", str(base / "missing.toml")],
                                cwd=ROOT, env=environment, capture_output=True, timeout=20)
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue(any(store.glob("seg-*.jsonl")), "The startup failure must produce a real log record")
        self.owned_files(store)
        self.readable(base)

    def test_symlinked_lock_cannot_change_a_foreign_file(self):
        base, store = self.directory("symlink")
        self.seed(store, lock=False)
        target = base / "foreign"
        target.write_bytes(b"foreign file")
        os.chmod(target, 0o600)
        before = target.stat()
        (store / ".lock").symlink_to(target)
        result = self.logs(base, "prune")
        self.assertNotEqual(result.returncode, 0)
        after = target.stat()
        self.assertEqual((before.st_uid, before.st_gid, before.st_mode),
                         (after.st_uid, after.st_gid, after.st_mode))
        self.assertEqual(target.read_bytes(), b"foreign file")

    def test_inaccessible_store_reports_permission_denied_instead_of_empty_success(self):
        base, store = self.directory("inaccessible")
        self.seed(store)
        blocked = base / "blocked"
        blocked.mkdir(mode=0o700)
        store.rename(blocked / "server")
        result = self.logs(base, "read", service=True, subdirectory="blocked")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("permission denied", result.stderr.lower())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--core", required=True, type=Path)
    args = parser.parse_args()
    if sys.platform != "linux" or os.geteuid() != 0:
        parser.error("Run this Linux permission check as root against a project-built core")
    CORE = args.core.resolve(strict=True)
    result = unittest.main(argv=[sys.argv[0]], exit=False)
    raise SystemExit(0 if result.result.wasSuccessful() else 1)
