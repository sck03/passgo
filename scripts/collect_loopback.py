"""Export and validate the UDP pause tests and H3 loopback experiment."""
import argparse
import collections
import csv
import json
from pathlib import Path


def records(source):
    with source.open(encoding="utf-8") as lines:
        passed = False
        for line in lines:
            # libtest may prefix the first record with the test name.
            start = line.find('{"')
            if start != -1:
                yield json.loads(line[start:])
            passed |= "test result: ok." in line
        if not passed:
            raise ValueError(f"Incomplete test log: {source}")


def write(path, rows):
    columns = dict.fromkeys(key for row in rows for key in row)
    with path.open("w", newline="", encoding="utf-8") as output:
        writer = csv.DictWriter(output, fieldnames=columns, lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)


def collect_udp(source):
    rows = [r for r in records(source) if "offered_while_paused" in r]
    keys = ("configured_budget_B", "path", "delivery", "protocol", "max_payload_B", "packet_type")
    if len({tuple(r.get(k) for k in keys) for r in rows}) != 63 or len(rows) != 63:
        raise ValueError("Expected 63 distinct UDP cases")
    return rows


def collect_h3(source, full):
    flows, groups, pending = [], [], []
    for r in records(source):
        if "case" not in r:
            continue
        case = r["case"]
        if case["carrier"] != "H3":
            raise ValueError("Expected H3 experiment")
        keys = dict(set=case["set"], cycle=case["cycle"], mode=case["mode"],
                    direction=r["direction"], group=len(groups) + 1)
        if "protocols" in r:
            if r["protocols"] != pending:
                raise ValueError(f"Unexpected flow order in {keys}")
            for row in flows[-len(pending):]:
                row["parallel_flows"] = len(pending)
            groups.append(dict(
                **keys, protocols="+".join(pending), cpu_us=r.get("process_cpu_micros"),
                pool_after_B=r.get("pool_after"), jain=r.get("jain_equal_payload_goodput"),
                **{f"{side}_{k}": v for side in ("client", "server") for k, v in r[side].items()},
                **{k: case.get(k) for k in ("configured_relay_rtt_ms", "jitter_ms", "loss_interval")},
                **r.get("relay", {}),
            ))
            pending.clear()
            continue
        pending.append(r["protocol"])
        d = r["last_datagrams"] or {}
        flows.append(dict(
            **keys, parallel_flows=None, protocol=r["protocol"],
            duration_ms=round(r["seconds"] * 1000, 3),
            app_mbps_per_direction=round(r["application_mbps_per_active_direction"], 3),
            bytes_per_direction=r["payload_bytes_per_active_direction"],
            initial_B=r["initial_bytes"], negotiated_B=r["negotiated_bytes"],
            send_peak_B=r["send_peak_bytes"], receive_peak_B=r["receive_peak_bytes"],
            last_rx_records=d.get("received"), last_queue_drops=d.get("queue_dropped"),
            last_inactive_drops=d.get("inactive_dropped"), last_sent=d.get("sent"),
            sampled_pool_peak_B=r["sampled_pool_peak"], sampled_rss_peak_B=r["sampled_resident_peak"],
            **{f"last_{k}": v for k, v in (d.get("detail") or {}).items()},
        ))
    if pending or not flows:
        raise ValueError("Incomplete H3 group")
    if full:
        counts = collections.Counter(r["set"] for r in flows)
        keys = ("set", "cycle", "mode", "parallel_flows", "direction", "protocol")
        if counts != {"main": 600, "full": 360, "pair": 24} or len(groups) != 840 or len(
            {tuple(r[k] for k in keys) for r in flows}
        ) != 984:
            raise ValueError("Expected 984 distinct H3 audit cases")
    return flows, groups


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("experiment", choices=("udp", "h3", "extended"))
    parser.add_argument("log", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    if args.experiment == "udp":
        write(args.output, collect_udp(args.log))
    else:
        flows, groups = collect_h3(args.log, args.experiment == "h3")
        write(args.output, flows)
        write(args.output.with_stem(args.output.stem + "-groups"), groups)


if __name__ == "__main__":
    main()
