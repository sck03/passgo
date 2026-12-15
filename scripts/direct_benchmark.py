"""Plan or compare four direct paths offline. Does not send traffic or configure a device."""

import argparse
import hashlib
import ipaddress
import json
import math
from pathlib import Path
import random
import statistics

ROOT = Path(__file__).resolve().parents[1]
ARMS = ("native", "nft", "core", "dae")
LABELS = (
    "device",
    "firmware",
    "passgo_build",
    "dae_build",
    "iperf_version",
    "scope",
    "dns",
    "sqm",
    "background_load",
    "rtt_method",
)
CONTROLS = LABELS + (
    "target4",
    "target6",
    "mtu",
    "seconds",
    "udp_bytes",
    "udp_bps",
    "sw_offload",
    "hw_offload",
)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def number(value, low=0, high=2**63, *, integer=False):
    require(
        type(value) in ((int,) if integer else (int, float))
        and low <= value <= high
        and math.isfinite(value),
        "invalid numeric observation",
    )
    return value


def schedule(rounds, seed):
    number(rounds, 3, 10, integer=True)
    rng = random.Random(number(seed, 0, 2**32 - 1, integer=True))
    for index in range(1, rounds + 1):
        for arm in rng.sample(ARMS, len(ARMS)):
            for family in (4, 6):
                for proto in ("tcp", "udp"):
                    yield f"r{index:02}-{arm}-v{family}-{proto}", arm, family, proto


def artifact(root, relative, limit=2**20):
    path = (root / relative).resolve()
    require(path.is_relative_to(root) and path.is_file(), "missing or external evidence: " + str(relative))
    with path.open("rb") as stream:
        raw = stream.read(limit + 1)
    require(0 < len(raw) <= limit, "empty or oversized evidence")
    return raw


def check_controls(c):
    require(isinstance(c, dict) and set(c) == set(CONTROLS), "incomplete controls")
    for key in LABELS:
        require(isinstance(c[key], str) and 0 < len(c[key].strip()) <= 160, "missing control: " + key)
    for key in ("sw_offload", "hw_offload"):
        require(type(c[key]) is bool, "unknown offload state")
    for key, lo, hi in [
        ("mtu", 1280, 65535),
        ("seconds", 5, 600),
        ("udp_bytes", 16, 1200),
        ("udp_bps", 1, 10**12),
    ]:
        number(c[key], lo, hi, integer=True)
    for f in (4, 6):
        require(ipaddress.ip_address(c[f"target{f}"]).version == f, "incorrect target family")


def delta(start, end):
    return number(number(end, integer=True) - number(start, integer=True), integer=True)


def net_delta(a, b, *, rx_only=False):
    if a is None and b is None:
        return None
    require(
        isinstance(a, dict) and isinstance(b, dict) and number(a["index"], 1, integer=True) == b["index"],
        "interface disappeared or changed",
    )
    rx, tx = (delta(a[k], b[k]) for k in ("rx", "tx"))
    return rx if rx_only else rx + tx


def direct_delta(before, after, family):
    def counters(item):
        require(isinstance(item, dict), "missing nft path observation")
        digest = item.get("digest")
        require(isinstance(digest, str) and len(digest) == 64 and all(c in '0123456789abcdef' for c in digest),
                "invalid capture digest")
        values = item.get("counters")
        require(isinstance(values, dict), "missing nft counter set")
        row = values.get(f"IPv{family}")
        require(isinstance(row, dict), "missing family-specific nft counter")
        result = []
        for key in ("packets", "bytes"):
            raw = row.get(key)
            require(isinstance(raw, str) and 1 <= len(raw) <= 20 and raw.isascii() and raw.isdigit(),
                    "invalid nft counter")
            result.append(number(int(raw), high=2**64 - 1, integer=True))
        return digest, *result

    tag, packets, size = counters(before)
    current, next_packets, next_size = counters(after)
    require(tag == current and next_packets > packets and next_size > size, "nft path changed or inactive")
    return next_packets - packets, next_size - size


def measure(root, case, arm, family, proto, controls):
    def read(name):
        return json.loads(artifact(root, Path(case) / name))

    meta = read("meta.json")
    check_controls(meta["controls"])
    require(meta["case"] == case and meta["controls"] == controls, "case or observed controls mismatch")
    proof = artifact(root, Path(case) / "path-proof", 256 * 1024)
    require(hashlib.sha256(proof).hexdigest() == meta["path_sha256"], "path evidence mismatch")
    a, b = read("before.json"), read("after.json")
    require(a["boot"] and a["boot"] == b["boot"], "router rebooted")
    duration = number(b["uptime"]) - number(a["uptime"])
    traffic = read("traffic.json")
    require(not traffic.get("error"), "traffic measurement failed")
    start = traffic["start"]
    require(
        start["version"] == controls["iperf_version"]
        and "accepted_connection" in start
        and "connecting_to" not in start,
        "not the expected iperf3 server output",
    )
    test = start["test_start"]
    require(
        test["protocol"] == proto.upper()
        and test["reverse"] == 0
        and test["bidir"] == 0
        and test["omit"] == 0
        and test["num_streams"] == 1
        and test["duration"] == controls["seconds"]
        and len(start["connected"]) == 1,
        "different traffic profile",
    )
    require(
        test["fqrate"] == 0 and (proto != "tcp" or test["target_bitrate"] == 0),
        "unexpected traffic generator pacing",
    )
    peer = ipaddress.ip_address(start["connected"][0]["local_host"])
    require(
        (getattr(peer, "ipv4_mapped", None) or peer) == ipaddress.ip_address(controls[f"target{family}"]),
        "not the receiver / wrong address family",
    )
    rx = traffic["end"]["sum_received"]
    require(isinstance(rx, dict) and rx.get("sender") is False, "receiver-side iperf3 summary required")
    seconds = number(rx["seconds"], 0.001, 1200)
    require(
        abs(seconds - controls["seconds"]) <= max(1, controls["seconds"] * 0.05)
        and seconds - 0.5 <= duration <= seconds + 10,
        "sampling interval does not bracket load",
    )
    payload = number(rx["bytes"], 1, integer=True)
    lan = net_delta(a["lan"], b["lan"], rx_only=True)
    tun = net_delta(a["tun"], b["tun"])
    require(lan is not None and lan >= payload, "ingress counters cannot account for receiver bytes")
    core_a, core_b = a["core"], b["core"]
    up = core = limit = None
    if core_a is not None or core_b is not None:
        require(
            isinstance(core_a, dict)
            and isinstance(core_b, dict)
            and all(core_a[k] == core_b[k] for k in ("instance", "generation", "network", "limit_Bps")),
            "core or budget changed",
        )
        up = delta(core_a["up"], core_b["up"])
        core = up + delta(core_a["down"], core_b["down"])
        limit = number(core_b["limit_Bps"], 1, integer=True)
    if arm == "core":
        require(
            tun is not None and tun >= payload and up is not None and up >= payload,
            "core DIRECT path not observed",
        )
    else:
        require(tun in (0, None) and core in (0, None), "supposed bypass entered PassGo")
        if arm == "nft":
            require(tun == 0 and core == 0, "active PassGo counters required for nft baseline")
            hits, direct_bytes = direct_delta(a.get("direct"), b.get("direct"), family)
            require(direct_bytes >= payload, "nft counters cannot account for receiver bytes")
    ticks = [delta(x, y) for x, y in zip(a["cpu"], b["cpu"], strict=True)]
    total, idle, soft = ticks
    require(total > 0 and idle + soft <= total, "invalid CPU interval")
    rss = None
    if arm == "native":
        require(a["process"] is None and b["process"] is None, "no forwarding daemon RSS for native")
    else:
        p, q = a["process"], b["process"]
        require(
            isinstance(p, dict) and isinstance(q, dict) and p["pid"] == q["pid"] and p["start"] == q["start"],
            "measurement process changed",
        )
        rss = max(number(p["rss_kib"], 1), number(q["rss_kib"], 1))
    rtt = read("rtt_ms.json")
    require(isinstance(rtt, list) and 20 <= len(rtt) <= 4096, "need 20..4096 RTT samples")
    metrics = {
        "goodput_bps": 8 * payload / seconds,
        "p95_rtt_ms": sorted(number(x) for x in rtt)[math.ceil(0.95 * len(rtt)) - 1],
        "cpu_pct": 100 * (total - idle) / total,
        "softirq_pct": 100 * soft / total,
        "rss_endpoint_max_kib": rss,
    }
    if proto == "udp":
        require(
            test["blksize"] == controls["udp_bytes"] and test["target_bitrate"] == controls["udp_bps"],
            "different UDP size or offered rate",
        )
        packets = number(rx["packets"], 1, integer=True)
        lost = number(rx["lost_packets"], 0, packets, integer=True)
        if arm == "nft":
            require(hits >= packets - lost, "nft counters cannot account for received UDP packets")
        metrics.update(pps=(packets - lost) / seconds, loss_pct=100 * lost / packets)
    return metrics, limit if arm in ("nft", "core") else None, (a["boot"], a["uptime"], b["uptime"])


def report(root, plan):
    require(plan["version"] == 1, "unsupported plan")
    controls = plan["controls"]
    check_controls(controls)
    cases = list(schedule(plan["rounds"], plan["seed"]))
    require(plan["order"] == [c[0] for c in cases], "plan order changed")
    groups = {}
    limits = set()
    invalid = {}
    last = None
    for case, arm, family, proto in cases:
        try:
            metrics, limit, interval = measure(root, case, arm, family, proto, controls)
            require(
                last is None or last[0] == interval[0] and last[2] <= interval[1],
                "different boot, reused interval or wrong run order",
            )
            last = interval
            if limit is not None:
                limits.add(limit)
            groups.setdefault(f"{arm}/v{family}/{proto}", []).append(metrics)
        except (ValueError, KeyError, OSError, TypeError, AttributeError, OverflowError) as e:
            invalid[case] = str(e)
    if len(limits) > 1:
        invalid["core_limit"] = "core limits differ; report as separate experiments"
    out = {
        "complete": not invalid,
        "scope": "operator evidence consistency, not independent hardware certification",
        "expected_samples": len(cases),
        "invalid": invalid,
        "core_limit_Bps": next(iter(limits)) if len(limits) == 1 else None,
    }
    if not invalid:
        out["groups"] = {
            g: {
                k: {"min": min(values), "median": statistics.median(values), "max": max(values)}
                for k in rows[0]
                if (values := [r[k] for r in rows if r[k] is not None])
            }
            for g, rows in groups.items()
        }
    return out


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("action", choices=["plan", "report"])
    p.add_argument("directory", type=Path)
    p.add_argument("--rounds", type=int, default=3)
    p.add_argument("--seed", type=int, default=1)
    args = p.parse_args()
    root = args.directory.resolve()
    private = (ROOT / ".local").resolve()
    require(private in root.parents, "use a private run directory below .local")
    if args.action == "plan":
        order = [c[0] for c in schedule(args.rounds, args.seed)]
        root.mkdir(parents=True, exist_ok=True)
        with (root / "plan.json").open("x", encoding="utf-8") as f:
            json.dump(
                dict(
                    version=1,
                    rounds=args.rounds,
                    seed=args.seed,
                    controls=dict.fromkeys(CONTROLS),
                    order=order,
                ),
                f,
                indent=2,
            )
        print(f"{len(order)} planned samples; no measurements or network changes")
    else:
        out = report(root, json.loads(artifact(root, "plan.json")))
        print(json.dumps(out, indent=2))
        return int(not out["complete"])
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (ValueError, OSError, KeyError, TypeError) as exc:
        raise SystemExit(str(exc))
