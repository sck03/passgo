"""Independent wire-v2 examples, using only Python's standard library.

RFC 8949 definite CBOR + the project's shortest RFC 9000 integer framing.
This encoder does not import or execute Rust. --check compares the checked-in
fixture; --emit prints it for an explicitly reviewed update.
"""
import argparse
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
FIXTURE = ROOT / "crates/protocol/tests/vectors-v2.json"


def cbor(value):
    def head(major, number):
        if number < 24:
            return bytes([(major << 5) | number])
        for width, code in ((1, 24), (2, 25), (4, 26), (8, 27)):
            if number < 1 << (width * 8):
                return bytes([(major << 5) | code]) + number.to_bytes(width, "big")
        raise ValueError("integer overflow")

    if value is None:
        return b"\xf6"
    if isinstance(value, bool):
        return b"\xf5" if value else b"\xf4"
    if isinstance(value, int):
        return head(0, value)
    if isinstance(value, bytes):
        return head(2, len(value)) + value
    if isinstance(value, str):
        data = value.encode("utf-8")
        return head(3, len(data)) + data
    if isinstance(value, list):
        return head(4, len(value)) + b"".join(map(cbor, value))
    raise TypeError(type(value))


def record(values):
    data = cbor(values)
    for width, bits, prefix in ((1, 6, 0), (2, 14, 1 << 14), (4, 30, 2 << 30), (8, 62, 3 << 62)):
        if len(data) < 1 << bits:
            return ((len(data) | prefix).to_bytes(width, "big") + data).hex()
    raise ValueError("record overflow")


def json_value(value):
    if isinstance(value, bytes):
        return {"bytes": value.hex()}
    if isinstance(value, list):
        return list(map(json_value, value))
    return value


def fixture():
    target = [0, "echo.invalid", 443]
    limits = [65536, 0, 65536]
    lease = bytes(range(32))
    attempt = bytes(range(16))
    contract = ["normal", "ordinary", 0, 0, 65536, 65536]
    cases = {
        "A_OPEN": [2, target, "tcp", ["stream"], limits],
        "A_OK": [2, lease, 1, "stream", limits, 15000],
        "A_ATTACH": [2, lease, 1, attempt, 8, None, ["stream"]],
        "A_ATTACHED": [2, 2, 8, 8, "stream"],
        "A_STATUS": [2, lease],
        "A_STATE": [2, 2, "detached"],
        "A_BYTES": [1, 0, b"abc"],
        "A_COMMIT": [1, 8, False],
        "A_PACKET": [1, 0, b""],
        "A_FIN": [1, 8],
        "A_FIN_ACK": [1, 8],
        "A_CLOSE": [1, "NORMAL"],
        "A_RESET": [1, "DENIED"],
        "A_ERROR": ["EXPIRED"],
        "B_OFFER": [2, target, "tcp", ["stream"], contract, limits],
        "B_ACCEPT": [2, "stream", contract, limits, 4096, 8192],
        "B_REJECT": ["DENIED"],
        "B_GRANT": [64],
        "B_BYTES": [0, b"abc"],
        "B_PACKET": [0, b""],
        "B_FIN": [8],
        "B_FIN_ACK": [8],
        "B_CLOSE": ["NORMAL"],
        "B_RESET": ["OFFSET"],
        "C_OPEN": [2, target, "tcp", ["stream"], ["page-repair", "plain"], limits],
        "C_OK": [2, "stream", "page-repair", limits],
        "C_SYMBOL": [0, 0, 0, 2, b"\x01\x02"],
        "C_SEAL": [0, 0, [2, 1], "tcp"],
        "C_PARITY": [0, 0, [2, 1], b"\x02\x02"],
        "C_NEED": [0, 2],
        "C_FILL": [0, 1, b"\x03"],
        "C_DONE": [0],
        "C_COMMIT": [0],
        "C_BYTES": [0, b"abc"],
        "C_PACKET": [0, b""],
        "C_FIN": [8],
        "C_FIN_ACK": [8],
        "C_CLOSE": ["NORMAL"],
        "C_RESET": ["LIMIT"],
        "A_CREDIT": [1, 8, 65544, False],
        "B_CREDIT": [8, 65544, False],
        "C_CREDIT": [8, 65544, False],
        "D_OPEN": [2, target, "tcp", ["stream"], limits],
        "D_OK": [2, lease, "stream", limits],
        "D_BIND": [2, lease, attempt],
        "D_BOUND": [2, attempt],
        "D_BYTES": [0, b"abc"],
        "D_PACKET": [0, b""],
        "D_COMMIT": [8],
        "D_CREDIT": [8, 65544, False],
        "D_FIN": [8],
        "D_FIN_ACK": [8],
        "D_CLOSE": ["NORMAL"],
        "D_RESET": ["DENIED"],
        "E_OPEN": [2, target, "tcp", ["stream"], ["sliding-code", "plain"], contract, limits],
        "E_OK": [2, "stream", "sliding-code", limits, contract],
        "E_SOURCE": [0, 0, 0, 3, b"abc"],
        "E_CODE": [0, 0, [[0, 0, 3, 3]], b"abc"],
        "E_MAP": [3],
        "E_NEED": [0, 3],
        "E_FILL_BYTES": [0, b"abc"],
        "E_BYTES": [0, b"abc"],
        "E_PACKET": [0, b""],
        "E_COMMIT": [8],
        "E_CREDIT": [8, 65544, False],
        "E_FIN": [8],
        "E_FIN_ACK": [8],
        "E_CLOSE": ["NORMAL"],
        "E_RESET": ["DENIED"],
    }
    valid, invalid = [], []
    for tag, fields in cases.items():
        valid.append({"tag": tag, "fields": json_value(fields), "record": record([tag] + fields)})
        # Each field gets a deliberately wrong CBOR primitive type. Optional
        # integers are tested with text because null is a valid value for them.
        for index in range(len(fields)):
            changed = fields.copy()
            changed[index] = "invalid" if (tag, index) in (("A_ATTACH", 5), ("A_ATTACHED", 3)) else None
            invalid.append({"case": f"{tag}/field-{index}", "record": record([tag] + changed)})
        invalid.append({"case": tag + "/missing-field", "record": record([tag] + fields[:-1])})
        invalid.append({"case": tag + "/extra-field", "record": record([tag] + fields + [None])})
    for family, address in ((4, b"\x7f\x00\x00\x01"), (6, b"\x00" * 15 + b"\x01")):
        fields = [1, [family, address, 443], "udp", ["native-dgram", "stream-dgram"], [65536, 1200, 65536]]
        valid.append({"tag": "A_OPEN", "fields": json_value(fields), "record": record(["A_OPEN"] + fields)})
    for cursor in (23, 24, 255, 256, 65535, 65536, (1 << 62) - 1):
        valid.append({"tag": "C_COMMIT", "fields": [cursor], "record": record(["C_COMMIT", cursor])})
    return json.dumps({"version": 2, "valid": valid, "invalid": invalid}, indent=2) + "\n"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--emit", action="store_true")
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    expected = fixture()
    if args.emit:
        print(expected, end="")
    else:
        if FIXTURE.read_text(encoding="utf-8") != expected:
            raise SystemExit("wire vectors differ; review the spec and fixture")
        values = json.loads(expected)
        print(f"wire v2: {len(values['valid'])} valid and {len(values['invalid'])} invalid vectors verified")
