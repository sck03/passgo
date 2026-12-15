"""Synthetic observations test the comparison, never stand in for router measurements."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import unittest

import direct_benchmark as bench


class Benchmark(unittest.TestCase):
    def setUp(self):
        base = bench.ROOT / ".local/tests"
        base.mkdir(parents=True, exist_ok=True)
        tmp = tempfile.TemporaryDirectory(dir=base, prefix="direct-matrix-")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.c = dict.fromkeys(bench.LABELS, "fixture") | dict(
            target4="192.0.2.1",
            target6="2001:db8::1",
            mtu=1500,
            seconds=10,
            udp_bytes=128,
            udp_bps=8192,
            sw_offload=False,
            hw_offload=False,
        )
        self.cases = list(bench.schedule(3, 42))
        self.plan = dict(version=1, rounds=3, seed=42, controls=self.c, order=[r[0] for r in self.cases])

    def sample(self, case, index=1):
        name, arm, family, proto = case
        root = self.root / name
        root.mkdir(exist_ok=True)
        proof = b"synthetic fixture - not physical evidence"
        (root / "path-proof").write_bytes(proof)

        def put(file, v):
            (root / file).write_text(json.dumps(v), encoding="utf-8")

        def snapshot(after):
            via = int(after and arm == "core")

            def link(idx, n):
                return dict(index=idx, tx=0, rx=n)

            return dict(
                boot="fixture",
                uptime=index * 15 + after * 10,
                cpu=[1000 + 100 * after, 400 + 30 * after, 100 + 20 * after],
                lan=link(1, 2000 * after),
                tun=link(2, via * 2000) if arm in ("nft", "core") else None,
                direct=dict(digest="a" * 64, counters={f"IPv{family}": dict(
                    packets=str(1 + 20 * after), bytes=str(100 + 1500 * after))}) if arm == "nft" else None,
                core=dict(
                    instance="fixture", generation=1, network=1, up=via * 1000, down=0, limit_Bps=100000
                )
                if arm in ("nft", "core")
                else None,
                process=None if arm == "native" else dict(pid=7, start=12, rss_kib=45 + after),
            )

        put("meta.json", dict(case=name, controls=self.c, path_sha256=hashlib.sha256(proof).hexdigest()))
        put("before.json", snapshot(0))
        put("after.json", snapshot(1))
        put("rtt_ms.json", list(range(1, 21)))
        test = dict(
            protocol=proto.upper(),
            reverse=0,
            bidir=0,
            omit=0,
            num_streams=1,
            duration=10,
            blksize=128,
            target_bitrate=8192 if proto == "udp" else 0,
            fqrate=0,
        )
        put(
            "traffic.json",
            dict(
                start=dict(
                    version=self.c["iperf_version"],
                    accepted_connection={},
                    connected=[dict(local_host=self.c[f"target{family}"])],
                    test_start=test,
                ),
                end=dict(sum_received=dict(sender=False, bytes=1000, seconds=10, packets=21, lost_packets=1)),
            ),
        )
        return root

    def test_full_matrix_and_incomplete_are_not_performance_claims(self):
        self.assertFalse(bench.report(self.root, self.plan)["complete"])
        for i, case in enumerate(self.cases):
            self.sample(case, i)
        out = bench.report(self.root, self.plan)
        self.assertTrue(out["complete"], out["invalid"])
        self.assertEqual(len(out["groups"]), 16)
        self.assertEqual(out["core_limit_Bps"], 100000)
        row = out["groups"]["nft/v6/udp"]
        for k, v in [
            ("pps", 2),
            ("cpu_pct", 70),
            ("softirq_pct", 20),
            ("p95_rtt_ms", 19),
            ("goodput_bps", 800),
        ]:
            self.assertEqual(row[k]["median"], v)
        self.assertNotIn("rss_endpoint_max_kib", out["groups"]["native/v4/tcp"])
        last = self.cases[-1]
        self.sample(last, 0)
        self.assertIn(last[0], bench.report(self.root, self.plan)["invalid"])

    def test_bad_paths_restarts_missing_counters_and_changed_controls_are_rejected(self):
        case = next(c for c in self.cases if c[1:] == ("nft", 4, "udp"))
        for file, keys, value in [
            ("after.json", ("tun", "rx"), 1),
            ("after.json", ("core", "up"), 1),
            ("after.json", ("direct",), None),
            ("after.json", ("direct", "digest"), "b" * 64),
            ("after.json", ("direct", "counters"), {"IPv6": {"packets":"30", "bytes":"1600"}}),
            ("after.json", ("direct", "counters", "IPv4", "packets"), "20"),
            ("after.json", ("direct", "counters", "IPv4", "bytes"), "1099"),
            ("after.json", ("direct", "counters", "IPv4", "bytes"), "99"),
            ("after.json", ("direct", "counters", "IPv4", "bytes"), str(2**64)),
            ("after.json", ("core",), None),
            ("after.json", ("boot",), "different"),
            ("after.json", ("core", "network"), 2),
            ("after.json", ("lan", "rx"), 0),
            ("after.json", ("cpu",), [1, 0, 0]),
            ("meta.json", ("controls", "hw_offload"), True),
            ("meta.json", ("path_sha256",), "wrong"),
            ("traffic.json", ("end", "sum_received", "sender"), True),
            ("traffic.json", ("start", "connecting_to"), {}),
            ("traffic.json", ("start", "test_start", "target_bitrate"), 1),
        ]:
            with self.subTest(file=file, keys=keys):
                p = self.sample(case) / file
                item = json.loads(p.read_text())
                dst = item
                for k in keys[:-1]:
                    dst = dst[k]
                dst[keys[-1]] = value
                p.write_text(json.dumps(item))
                with self.assertRaises(ValueError):
                    bench.measure(self.root, *case, self.c)

    @unittest.skipUnless(sys.platform == "linux", "requires Linux procfs and sysfs")
    def test_sampler_only_observes_real_loopback_and_existing_process(self):
        result = subprocess.run(
            ["sh", str(bench.ROOT / "scripts/sample_direct.sh"), "lo", "pg-noif", str(os.getpid())],
            check=True,
            capture_output=True,
            text=True,
            timeout=4,
        )
        s = json.loads(result.stdout)
        self.assertIsNone(s["tun"])
        self.assertGreater(s["lan"]["index"], 0)
        self.assertEqual(s["process"]["pid"], os.getpid())
        self.assertGreater(s["process"]["rss_kib"], 0)
        self.assertGreater(s["cpu"][0], s["cpu"][1])
        self.assertTrue(s["boot"])

    @unittest.skipUnless(sys.platform == "linux" and shutil.which("iperf3"), "requires Linux and iperf3")
    def test_real_udp_receiver_json_and_loopback_counters(self):
        # Parser smoke only: the path proof and RTT still come from a fixture.
        self.c.update(target4="127.0.0.1", seconds=5)
        self.c["iperf_version"] = (
            "iperf " + subprocess.check_output(["iperf3", "--version"], text=True).split()[1]
        )
        case = next(c for c in self.cases if c[1:] == ("native", 4, "udp"))
        root = self.sample(case)
        with socket.socket() as temp:
            temp.bind((self.c["target4"], 0))
            port = temp.getsockname()[1]
        args = ["-4", "-p", str(port), "-J"]
        sampler = ["sh", str(bench.ROOT / "scripts/sample_direct.sh"), "lo", "pg-noif", "-"]
        with (
            (root / "traffic.json").open("wb") as log,
            subprocess.Popen(["iperf3", "-s", "-1", "-B", self.c["target4"], *args], stdout=log) as server,
        ):
            try:
                # Don't consume the one-off listener by probing it with a second connection.
                for _ in range(100):
                    self.assertIsNone(server.poll())
                    if any(
                        r.split()[1:4] == [f"0100007F:{port:04X}", "00000000:0000", "0A"]
                        for r in Path("/proc/net/tcp").read_text().splitlines()[1:]
                    ):
                        break
                    time.sleep(0.03)
                else:
                    self.fail("loopback listener did not become ready")
                (root / "before.json").write_bytes(subprocess.check_output(sampler, timeout=4))
                subprocess.run(
                    [
                        "iperf3",
                        "-c",
                        self.c["target4"],
                        *args,
                        "-u",
                        "-b",
                        str(self.c["udp_bps"]),
                        "-l",
                        str(self.c["udp_bytes"]),
                        "-t",
                        str(self.c["seconds"]),
                    ],
                    check=True,
                    stdout=subprocess.DEVNULL,
                    timeout=12,
                )
                self.assertEqual(server.wait(timeout=4), 0)
                (root / "after.json").write_bytes(subprocess.check_output(sampler, timeout=4))
            finally:
                if server.poll() is None:
                    server.kill()
        metrics, _, _ = bench.measure(self.root, *case, self.c)
        self.assertGreater(metrics["pps"], 0)


if __name__ == "__main__":
    unittest.main()
