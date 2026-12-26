"""Opt-in SOCKS/HTTP checks through a pinned terminal-to-router SSH forwarding path.

Uses ignored private profiles and pinned keys. Changes no service, route, DNS or
firewall. Only its unique terminal SSH process and temporary files are removed.
"""
import argparse
import collections
import json
import re
import shlex
import socket
import stat
import time
import uuid
from pathlib import Path

import paramiko
import tomllib

ROOT = Path(__file__).resolve().parents[1]
PRIVATE = ROOT / ".local/private"
PROFILES = {"terminal": "dns-test-device.json", "router": "router-test.json", "vps": "current-vps.json"}
KEYS = {"terminal": [PRIVATE / "dns-test-device-known-hosts", Path.home() / ".ssh/known_hosts"],
        "router": [PRIVATE / "router-known-hosts"], "vps": [PRIVATE / "vps-known-hosts"]}

def connect(name):
    settings = json.loads((PRIVATE / PROFILES[name]).read_text())
    host, port = settings["host"], settings.get("port", 22)
    known = paramiko.HostKeys()
    for path in KEYS[name]:
        if path.is_file():
            known.load(str(path))
    expected = known.lookup(f"[{host}]:{port}") or known.lookup(host)
    if not expected:
        raise RuntimeError("Missing pinned " + name + " host key")
    transport = paramiko.Transport(socket.create_connection((host, port), timeout=10))
    transport.start_client(timeout=10)
    if not any(key.asbytes() == transport.get_remote_server_key().asbytes() for key in expected.values()):
        transport.close()
        raise RuntimeError("Pinned " + name + " host key mismatch")
    transport.auth_password(settings["username"], settings["password"])
    return transport, settings

def execute(transport, command, timeout=40, limit=262144):
    channel = transport.open_session(timeout=10)
    channel.exec_command(command)
    out, error = bytearray(), bytearray()
    deadline = time.monotonic() + timeout
    try:
        while True:
            if channel.recv_ready(): out.extend(channel.recv(32768))
            if channel.recv_stderr_ready(): error.extend(channel.recv_stderr(32768))
            if len(out) + len(error) > limit: raise RuntimeError("Bounded remote output exceeded")
            if channel.exit_status_ready() and not channel.recv_ready() and not channel.recv_stderr_ready(): break
            if time.monotonic() >= deadline: raise TimeoutError("Bounded remote command timed out")
            time.sleep(.01)
        return channel.recv_exit_status(), bytes(out), bytes(error)
    finally:
        channel.close()

def checked(transport, command, timeout=15, limit=262144):
    code, out, error = execute(transport, command, timeout, limit)
    if code: raise RuntimeError("Remote check failed with status " + str(code))
    return out

def read(sftp, path, limit=1048576):
    info = sftp.lstat(path)
    if not stat.S_ISREG(info.st_mode) or info.st_size > limit: raise RuntimeError("Invalid bounded remote file")
    with sftp.open(path, "rb") as stream: return stream.read(limit + 1)

def network(terminal):
    return {"route": checked(terminal, "ip -4 -j route show default"),
            "dns": checked(terminal, "cat /etc/resolv.conf")}

def logs(transport, name):
    command = "/usr/bin/passgo logs --role client read" if name == "router" else (
        "set -eu; rev=$(cat /opt/passgo-vps/current); case \"$rev\" in *[!a-f0-9]*) exit 1;; esac; "
        "test \"${#rev}\" = 40; /opt/passgo-vps/releases/$rev/passgo logs --role server read")
    return json.loads(checked(transport, command, limit=1048576))

def added(before, after):
    def parse(raw):
        rows = []
        for line in raw.get("text", "").splitlines():
            body = line.split("]: ", 1)[-1]
            row = dict(re.findall(r"\b([a-z_]+)=([^ ]+)", body))
            row["event"] = body.split(" ", 1)[0]
            rows.append(row)
        return rows
    def key(row): return tuple(sorted((k, v) for k, v in row.items() if k != "occurrences"))
    counts = collections.Counter()
    for row in parse(before): counts[key(row)] += int(row.get("occurrences", 1))
    result = []
    for row in parse(after):
        prior, amount = counts[key(row)], int(row.get("occurrences", 1))
        counts[key(row)] = max(0, prior - amount)
        if amount > prior:
            result.append({k: row.get(k) for k in ("event", "stage", "cause", "protocol", "carrier", "target_port", "elapsed_ms", "trace")})
    return result

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--preflight", action="store_true")
    parser.add_argument("--router-proxy-port", type=int, help="Explicit port of a separately owned router test instance")
    parser.add_argument("--observe-endpoint", help="Read-only control endpoint of the separately owned instance")
    args = parser.parse_args()
    output = ROOT / ".local/reports" / ("non-tun-" + uuid.uuid4().hex[:12])
    output.mkdir(parents=True)
    connections = {}
    remote, pid, sftp = None, None, None
    remote_created = False
    try:
        for name in PROFILES: connections[name] = connect(name)
        terminal, _ = connections["terminal"]
        router, router_settings = connections["router"]
        vps, _ = connections["vps"]
        router_sftp = paramiko.SFTPClient.from_transport(router)
        try:
            config_raw = read(router_sftp, "/etc/passgo/client.toml")
            config = tomllib.loads(config_raw.decode())
        finally: router_sftp.close()
        listener = next(address for address in config["listen"] if address.startswith("127.0.0.1:"))
        local_port = int(listener.rsplit(":", 1)[1])
        if args.router_proxy_port is not None:
            if not 1 <= args.router_proxy_port <= 65535: raise ValueError("Invalid explicit proxy port")
            local_port = args.router_proxy_port
        before_network = network(terminal)
        routes = json.loads(before_network["route"])
        if not any(route.get("gateway") == router_settings["host"] for route in routes):
            raise RuntimeError("Terminal default gateway is not the pinned router")
        versions = {"router": checked(router, "/usr/bin/passgo --version").decode().strip(),
                    "vps": checked(vps, "pid=$(systemctl show passgo-server -p MainPID --value); /proc/$pid/exe --version").decode().strip()}
        checked(terminal, "command -v ssh; command -v curl; command -v python3")
        print(json.dumps({"preflight": True, "versions": versions, "router_tun_configured": bool(config.get("tun")),
                          "method": "terminal SSH to pinned router loopback mixed listener; no TUN ingress"}), flush=True)
        if args.preflight: return
        before = {name: logs(connections[name][0], name) for name in ("router", "vps")}
        for name, value in before.items(): (output / (name + "-before.private.json")).write_text(json.dumps(value))
        sftp = paramiko.SFTPClient.from_transport(terminal)
        remote = "/tmp/passgo-notun-" + uuid.uuid4().hex
        sftp.mkdir(remote, mode=0o700)
        remote_created = True
        lookup = router_settings["host"] if router_settings.get("port", 22) == 22 else f"[{router_settings['host']}]:{router_settings['port']}"
        files = {"password": router_settings["password"].encode(),
                 "askpass": ("#!/bin/sh\nexec cat " + shlex.quote(remote + "/password") + "\n").encode(),
                 "known_hosts": (lookup + " " + router.get_remote_server_key().get_name() + " " + router.get_remote_server_key().get_base64() + "\n").encode()}
        for name, body in files.items():
            with sftp.open(remote + "/" + name, "wb") as stream: stream.write(body)
            sftp.chmod(remote + "/" + name, 0o700 if name == "askpass" else 0o600)
        port = int(checked(terminal, "python3 -c 'import socket;s=socket.socket();s.bind((\"127.0.0.1\",0));print(s.getsockname()[1]);s.close()'").strip())
        destination = router_settings["username"] + "@" + router_settings["host"]
        command = ["ssh", "-N", "-T", "-p", str(router_settings.get("port", 22)), "-o", "StrictHostKeyChecking=yes",
                   "-o", "UserKnownHostsFile=" + remote + "/known_hosts", "-o", "ExitOnForwardFailure=yes",
                   "-o", "ConnectTimeout=10", "-o", "PasswordAuthentication=yes", "-o", "PubkeyAuthentication=no",
                   "-L", f"127.0.0.1:{port}:127.0.0.1:{local_port}", destination]
        launch = "SSH_ASKPASS=" + shlex.quote(remote + "/askpass") + " SSH_ASKPASS_REQUIRE=force DISPLAY=:0 " + shlex.join(command)
        pid = int(checked(terminal, launch + " </dev/null >" + shlex.quote(remote + "/ssh.log") + " 2>&1 & echo $!", timeout=15).strip())
        for _ in range(40):
            code, _, _ = execute(terminal, f"python3 -c 'import socket;s=socket.create_connection((\"127.0.0.1\",{port}),.3);s.close()'", timeout=3)
            if code == 0: break
            time.sleep(.25)
        else: raise RuntimeError("Owned terminal SSH forwarding did not become ready")
        requests = []
        for mode in ("socks5h", "http"):
            for name, url in (("github", "https://github.com/"), ("youtube", "https://www.youtube.com/"),
                              ("google", "https://www.google.com/"), ("http", "http://example.com/")):
                command = ["curl", "-q", "-4", "--http1.1", "--compressed", "--proxy", f"{mode}://127.0.0.1:{port}",
                           "--noproxy", "", "--silent", "--show-error", "--connect-timeout", "8", "--max-time", "30",
                           "--max-filesize", "10485760", "-o", "/dev/null", "--write-out", "%{http_code} %{time_total} %{size_download}", url]
                code, raw, error = execute(terminal, "exec " + shlex.join(command), timeout=36, limit=8192)
                fields = raw.decode().split()
                row = {"mode": mode, "case": name, "exit": code, "http_code": int(fields[0]) if fields else 0,
                       "seconds": float(fields[1]) if len(fields)>1 else None, "bytes": int(fields[2]) if len(fields)>2 else 0}
                row["completed"] = code == 0 and 200 <= row["http_code"] < 400
                if args.observe_endpoint:
                    state = json.loads(checked(router, "/usr/bin/passgo control --endpoint " + shlex.quote(args.observe_endpoint) + " status"))
                    row["core_events"] = dict(collections.Counter(event["reason"].split()[0] for event in state["events"]))
                requests.append(row)
                (output / f"{mode}-{name}.private.log").write_bytes(raw + b"\n" + error)
                print(json.dumps(row), flush=True)
        time.sleep(3)
        after = {name: logs(connections[name][0], name) for name in ("router", "vps")}
        for name, value in after.items(): (output / (name + "-after.private.json")).write_text(json.dumps(value))
        after_network = network(terminal)
        router_sftp = paramiko.SFTPClient.from_transport(router)
        try: unchanged_config = read(router_sftp, "/etc/passgo/client.toml") == config_raw
        finally: router_sftp.close()
        summary = {"schema": 1, "versions": versions, "requests": requests, "completed": sum(row["completed"] for row in requests),
                   "total": len(requests), "terminal_network_unchanged": before_network == after_network,
                   "router_configuration_unchanged": unchanged_config,
                   "new_log_events": {name: added(before[name], after[name]) for name in before},
                   "log_loss_delta": {name: {key: after[name].get(key,0)-before[name].get(key,0) for key in ("dropped","evicted","write_failed","invalid")} for name in before}}
        (output / "summary.json").write_text(json.dumps(summary, indent=2))
        print(json.dumps(summary), flush=True)
        if summary["completed"] != summary["total"] or not unchanged_config or before_network != after_network:
            raise RuntimeError("Non-TUN acceptance failed; original evidence retained")
    finally:
        if pid and remote:
            terminal = connections["terminal"][0]
            # A PID can be reused: the unique known-hosts path must still be in argv.
            command = "python3 -c " + shlex.quote("import os,signal; p=" + str(pid) + "; marker=" + repr(remote) + "; data=open('/proc/%d/cmdline'%p,'rb').read() if os.path.exists('/proc/%d'%p) else b''; os.kill(p,signal.SIGTERM) if marker.encode() in data else None")
            execute(terminal, command, timeout=5)
        if sftp and remote_created:
            for name in ("password", "askpass", "known_hosts", "ssh.log"):
                try: sftp.remove(remote + "/" + name)
                except FileNotFoundError: pass
            sftp.rmdir(remote)
        if sftp:
            sftp.close()
        for transport, _ in connections.values(): transport.close()

if __name__ == "__main__": main()
