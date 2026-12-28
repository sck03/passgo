"""Create/check a private real-network evidence manifest. Never changes networking.

This validates completeness, revision and recorded observations, not the physical
truth of a manually supplied report. Execute the named tests before attaching it.
"""
import argparse
import hashlib
import json
import math
import subprocess
from pathlib import Path
from protocol_catalog import PROTOCOLS

ROOT = Path(__file__).resolve().parents[1]
MAX_REPORT = 1024 * 1024
PLATFORMS = ("windows", "linux", "android", "ios", "macos", "openwrt")


def cases():
    result = {}
    for protocol in PROTOCOLS:
        for kind in ("tcp", "udp"):
            for ingress in ("ipv4", "ipv6"):
                for egress in ("ipv4", "ipv6"):
                    key = f"{protocol}-{kind}-{ingress}-{egress}"
                    result[key] = {"protocol": protocol, "kind": kind, "node_family": ingress,
                                   "target_family": egress, "target_received": True,
                                   "payload_integrity": True, "public_path_verified": True}
    result.update({
        "dns-no-leak": {"explicit_resolver_verified": True, "a_and_aaaa": True,
                        "proxy_failure_no_local_fallback": True, "observed_physical_dns": True},
        "strict-family": {"ipv4_blackhole": True, "ipv6_blackhole": True, "no_strict_fallback": True},
        "native-udp": {"h3_datagrams_negotiated": True, "h2_native_rejected": True, "no_ambiguous_replay": True},
        "pmtu": {"ipv6_reduced_mtu": True, "oversize_not_truncated": True},
        "authorization": {"denied_no_dial_or_send": True, "unknown_public_denied": True, "no_retry": True},
        "physical-network-change": {"real_interface_change": True, "anchor_same_target_socket": True,
                                    "non_resumable_failure_reported": True, "new_flow_recovered": True},
        "system-recovery": {"owned_routes_restored_v4_v6": True, "dns_restored": True,
                            "unowned_settings_unchanged": True, "crash_recovery": True},
        "sleep-resume": {"physical_device": True, "suspend_resume": True, "no_dns_or_ipv6_leak": True},
        "private-ca": {"selected_node_only": True, "wrong_name_rejected": True, "expired_rejected": True,
                       "untrusted_rejected": True, "system_store_unchanged": True},
        "accessibility": {"physical_device": True, "screen_reader": True, "keyboard_or_switch_control": True,
                          "large_text": True, "contrast": True, "error_and_confirmation_announced": True},
        "steady-state": {"duration_seconds_at_least": 86400, "integrity_errors": 0,
                         "bounded_rss_and_tasks": True, "shared_budget_measured": True,
                         "idle_no_synthetic_traffic": True},
    })
    return result


def load(path):
    with path.open("rb") as stream:
        raw = stream.read(MAX_REPORT + 1)
    if len(raw) > MAX_REPORT:
        raise ValueError("report too large")
    return json.loads(raw), raw


def verify(manifest, directory, commit):
    if not isinstance(manifest, dict) or manifest.get("version") != 1 or manifest.get("source_commit") != commit:
        raise ValueError("manifest version/source revision mismatch")
    if manifest.get("platform") not in PLATFORMS:
        raise ValueError("unsupported platform")
    records = manifest.get("records", [])
    if not isinstance(records, list) or len(records) > 128:
        raise ValueError("invalid record count")
    indexed = {}
    for record in records:
        if not isinstance(record, dict) or not isinstance(record.get("case_id"), str):
            raise ValueError("invalid record")
        key = record["case_id"]
        if key in indexed or key not in cases():
            raise ValueError("duplicate/unknown case")
        indexed[key] = record
    results = []
    for key, expected in cases().items():
        record = indexed.get(key)
        state = "unverified"
        if record:
            try:
                relative = Path(record["artifact"])
                if relative.is_absolute() or ".." in relative.parts:
                    raise ValueError("evidence must stay inside its run directory")
                path = (directory / relative).resolve()
                if not path.is_relative_to(directory.resolve()):
                    raise ValueError("evidence escapes run directory")
                evidence, raw = load(path)
                if not isinstance(evidence, dict):
                    raise ValueError("invalid evidence")
                if hashlib.sha256(raw).hexdigest() != record["sha256"]:
                    raise ValueError("evidence digest mismatch")
                if any(evidence.get(k) != v for k, v in {
                    "case_id": key, "source_commit": commit, "platform": manifest["platform"],
                    "kind": "real_network", "passed": True,
                }.items()):
                    raise ValueError("evidence identity/scope/result mismatch")
                observations = evidence["observations"]
                if not isinstance(observations, dict):
                    raise ValueError("invalid observations")
                for name, value in expected.items():
                    actual = observations.get(name)
                    if name.endswith("_at_least"):
                        if type(actual) not in (int, float) or not math.isfinite(actual) or actual < value:
                            raise ValueError("duration gate unmet")
                    elif type(actual) is not type(value) or actual != value:
                        raise ValueError("required observation missing")
                state = "evidence_complete"
            except (OSError, ValueError, KeyError, TypeError):
                state = "invalid_evidence"
        results.append({"case_id": key, "status": state})
    return {"version": 1, "source_commit": commit, "platform": manifest["platform"],
            "evidence_complete": all(r["status"] == "evidence_complete" for r in results), "cases": results}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("--init", choices=PLATFORMS)
    args = parser.parse_args()
    path = args.manifest.resolve()
    if not path.is_relative_to((ROOT / ".local").resolve()):
        parser.error("keep private acceptance manifests and evidence under .local")
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    if args.init:
        if subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT, text=True).strip():
            parser.error("commit source changes before creating revision-specific acceptance evidence")
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("x", encoding="utf-8") as stream:
            json.dump({"version": 1, "source_commit": commit, "platform": args.init,
                       "records": [], "required_observations": cases()}, stream, indent=2)
        print(json.dumps({"created": True, "required_cases": len(cases()), "network_changes": False}))
        return 0
    try:
        report = verify(load(path)[0], path.parent, commit)
        print(json.dumps(report))
        return 0 if report["evidence_complete"] else 1
    except (ValueError, OSError, KeyError, TypeError):
        print(json.dumps({"evidence_complete": False, "error": "invalid_manifest"}))
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
