#!/usr/bin/env python3
"""Foreground, per-session SSH tunnels and mobile viewers. Python 3.10+."""
import argparse
import json
import os
from pathlib import Path
import queue
import re
import shlex
import socket
import subprocess
import sys
import threading
import time
import uuid
from urllib.request import ProxyHandler, build_opener


def port(value):
    if type(value) is not int or not 1 <= value <= 65535:
        raise ValueError("ports must be integers within 1..65535")
    return value


def load_config(path):
    data = json.loads(Path(path).read_text(encoding="utf-8"))
    host = data.get("ssh_host", "")
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.@-]*", host):
        raise ValueError("ssh_host must be an SSH config alias or user@host (not options)")
    data.setdefault("ssh", "ssh")
    data.setdefault("adb", "adb")
    data.setdefault("scrcpy", "scrcpy")
    data.setdefault("remote_adb_port", 5037)
    port(data["remote_adb_port"])
    for field in ("ssh", "adb", "scrcpy"):
        if not isinstance(data[field], str) or not data[field]:
            raise ValueError(field + " must be an executable name or path")
    return data


def ssh_base(config):
    return [config["ssh"], "-T", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes",
            "-o", "ConnectTimeout=20", "-o", "ServerAliveInterval=10", "-o", "ServerAliveCountMax=3"]


def forward_command(config, bindings):
    result = ssh_base(config) + ["-N", "-o", "ExitOnForwardFailure=yes"]
    for local, remote in bindings:
        result += ["-L", f"127.0.0.1:{port(local)}:127.0.0.1:{port(remote)}"]
    return result + [config["ssh_host"]]


def free_ports(count):
    held = []
    try:
        for _ in range(count):
            sock = socket.socket()
            held.append(sock)
            if os.name == "nt":
                sock.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
            sock.bind(("127.0.0.1", 0))
        return [sock.getsockname()[1] for sock in held]
    finally:
        for sock in held:
            sock.close()


def adb_ready(local_port):
    try:
        with socket.create_connection(("127.0.0.1", local_port), timeout=0.2) as sock:
            sock.settimeout(0.5)
            sock.sendall(b"000chost:version")
            reply = b""
            while len(reply) < 4:
                block = sock.recv(4 - len(reply))
                if not block:
                    return False
                reply += block
            return reply == b"OKAY"
    except OSError:
        return False


def stop_owned(child):
    """Only Popen objects created by this invocation; never process-name/tree kills."""
    if child is not None:
        if child.poll() is None:
            child.terminate()
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                child.kill()
        child.wait(timeout=5)


class Session:
    def __init__(self, state_root, kind):
        self.directory = Path(state_root).expanduser().resolve() / uuid.uuid4().hex
        self.directory.mkdir(parents=True, mode=0o700)
        self.log = (self.directory / "session.log").open("ab", buffering=0)
        self.children = []
        self.leases = []
        self.receipt = {"kind": kind, "session": self.directory.name,
                        "launcher_pid": os.getpid(), "state": "starting", "started_epoch": time.time()}
        self.save()

    def save(self):
        target = self.directory / "receipt.json"
        temp = target.with_suffix(".new")
        temp.write_text(json.dumps(self.receipt, indent=2), encoding="utf-8")
        os.replace(temp, target)

    def start(self, args, lease=False, env=None):
        child = subprocess.Popen(args, stdin=subprocess.PIPE if lease else subprocess.DEVNULL,
                                 stdout=subprocess.PIPE if lease else self.log, stderr=self.log,
                                 env=env, creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0)
        (self.leases if lease else self.children).append(child)
        return child

    def close(self):
        errors = []
        for child in reversed(self.children):
            try:
                stop_owned(child)
            except (OSError, subprocess.TimeoutExpired) as error:
                errors.append(type(error).__name__)
        for child in self.leases:
            try:
                if child.stdin:
                    child.stdin.close()
                try:
                    child.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    stop_owned(child)
            except (OSError, subprocess.TimeoutExpired) as error:
                errors.append(type(error).__name__)
        terminal = all(child.poll() is not None for child in self.children + self.leases)
        self.receipt.update(closed_epoch=time.time(), owned_processes_terminal=terminal)
        if errors or not terminal:
            self.receipt.update(state="cleanup_failed", cleanup_errors=errors)
        self.save()
        self.log.close()
        return terminal and not errors


def handshake(child, timeout=30):
    result = queue.Queue()
    def read():
        try:
            result.put(child.stdout.readline(65537))
        except OSError as error:
            result.put(error)
    threading.Thread(target=read, daemon=True).start()
    try:
        line = result.get(timeout=timeout)
    except queue.Empty:
        raise TimeoutError("remote lease did not answer") from None
    if isinstance(line, Exception):
        raise line
    if not line or len(line) > 65536:
        raise ValueError("missing or oversized remote lease handshake")
    return json.loads(line)


# Atomic mkdir arbitrates across client machines. EOF releases only our own lease.
# A crashed host can leave a stale directory; never delete another client's lease automatically.
ANDROID_RESERVE = r'''
import json, secrets, socket, sys
from pathlib import Path
root = Path.home()/'.cache'/'remotekit'/'scrcpy-reservations'
root.mkdir(mode=0o700, parents=True, exist_ok=True)
owned = None
try:
    for _ in range(256):
        p = 30000 + secrets.randbelow(25000)
        candidate = root/str(p)
        try: candidate.mkdir(mode=0o700)
        except FileExistsError: continue
        try:
            with socket.socket() as s: s.bind(('127.0.0.1', p))
        except OSError:
            candidate.rmdir()
            continue
        owned = candidate
        (owned/'owner').write_text(sys.argv[1])
        print(json.dumps({'port': p, 'session': sys.argv[1]}), flush=True)
        sys.stdin.read()
        break
    else: raise RuntimeError('No remote mirror port available')
finally:
    if owned is not None:
        (owned/'owner').unlink()
        owned.rmdir()
'''


def start_forward(session, config, remote_ports, adb=False):
    # Probing a free port cannot reserve it for SSH. Retry bind failures instead of
    # adopting an unrelated listener, and require our child to remain alive.
    for _ in range(5):
        local = free_ports(len(remote_ports))
        child = session.start(forward_command(config, list(zip(local, remote_ports))))
        deadline = time.monotonic() + 25
        while child.poll() is None and time.monotonic() < deadline:
            if adb and adb_ready(local[0]):
                time.sleep(0.15)
                if child.poll() is None:
                    return child, local
            elif not adb:
                try:
                    with socket.create_connection(("127.0.0.1", local[0]), timeout=0.2):
                        time.sleep(0.15)
                        if child.poll() is None:
                            return child, local
                except OSError:
                    pass
            time.sleep(0.1)
        stop_owned(child)
    raise RuntimeError("could not establish private SSH forward; inspect session.log")


def wait_viewer(viewer, dependencies):
    while viewer.poll() is None:
        if any(child.poll() is not None for child in dependencies):
            raise ConnectionError("session transport/lease exited; command is not replayed")
        time.sleep(0.2)
    return viewer.returncode


def android(session, config, args):
    reservation = None
    remote_ports = [config["remote_adb_port"]]
    if args.command == "android-mirror":
        remote_python = config.get("remote_python", "python3")
        command = shlex.join([remote_python, "-u", "-c", ANDROID_RESERVE, session.directory.name])
        reservation = session.start(ssh_base(config) + [config["ssh_host"], command], lease=True)
        info = handshake(reservation)
        if info.get("session") != session.directory.name:
            raise ValueError("remote lease identity mismatch")
        remote_ports.append(port(info["port"]))
    tunnel, local = start_forward(session, config, remote_ports, adb=True)
    env = dict(os.environ, ADB_SERVER_SOCKET=f"tcp:127.0.0.1:{local[0]}", ADB=config["adb"])
    session.receipt.update(state="running", adb_port=local[0], tunnel_pid=tunnel.pid)
    session.save()
    print(json.dumps({"receipt": str(session.directory / "receipt.json"),
                      "adb_server_socket": env["ADB_SERVER_SOCKET"]}), flush=True)
    if args.command == "adb-tunnel":
        return tunnel.wait()
    serial = args.serial or config.get("serial")
    if args.command == "adb":
        argv = list(args.adb_args)
        if argv[:1] == ["--"]:
            argv.pop(0)
        if not argv:
            raise ValueError("provide an adb command after --")
        # ADB permits endpoint flags and server lifecycle commands before the
        # subcommand. This wrapper always owns the endpoint; use stock adb for
        # intentionally managing servers, outside a RemoteKit session.
        if argv[0].startswith("-") or argv[0] in {"start-server", "kill-server", "server", "nodaemon"}:
            raise ValueError("ADB endpoint/server-management arguments are not supported")
        command = [config["adb"], "-H", "127.0.0.1", "-P", str(local[0])]
        if serial:
            command += ["-s", serial]
        child = session.start(command + argv, env=env)
        return wait_viewer(child, [tunnel])
    if not serial:
        raise ValueError("android-mirror requires --serial or configured serial")
    command = [config["scrcpy"], f"--serial={serial}", "--force-adb-forward",
               f"--port={remote_ports[1]}", f"--tunnel-port={local[1]}",
               "--no-audio", f"--max-size={args.max_size}", f"--max-fps={args.max_fps}",
               f"--video-bit-rate={args.bit_rate}", "--window-title=RemoteKit Android"]
    if args.view_only or args.headless:
        command += ["--no-control"]
    if args.headless:
        if not args.record:
            raise ValueError("--headless requires --record")
        command += ["--no-window"]
    if args.record:
        command += [f"--record={Path(args.record).expanduser().resolve()}"]
    if args.seconds:
        command += [f"--time-limit={args.seconds}"]
    viewer = session.start(command, env=env)
    session.receipt.update(viewer_pid=viewer.pid, serial=serial)
    session.save()
    return wait_viewer(viewer, [tunnel, reservation])


def iphone(session, config, args):
    lease_command = config.get("iphone_lease_command")
    viewer_command = config.get("iphone_viewer_command")
    if not isinstance(lease_command, list) or not lease_command or not all(isinstance(s, str) for s in lease_command):
        raise ValueError("iphone_lease_command must be an argv array for the remote capture lease")
    if not isinstance(viewer_command, list) or not viewer_command or not all(isinstance(s, str) for s in viewer_command):
        raise ValueError("iphone_viewer_command must be an argv array with a {url} placeholder")
    if not any("{url}" in item for item in viewer_command):
        raise ValueError("iphone_viewer_command must contain {url}")
    lease = session.start(ssh_base(config) + [config["ssh_host"], shlex.join(lease_command)], lease=True)
    info = handshake(lease, timeout=65)
    remote_port = port(info["port"])
    token = info.get("token")
    if not isinstance(token, str) or not re.fullmatch(r"[A-Za-z0-9_-]{16,256}", token):
        raise ValueError("lease token must be a URL-safe random capability")
    ended = threading.Event()
    def ping():
        while not ended.wait(8):
            try:
                lease.stdin.write(b"ping\n")
                lease.stdin.flush()
            except (OSError, ValueError):
                break
    worker = threading.Thread(target=ping, daemon=True)
    worker.start()
    try:
        tunnel, local = start_forward(session, config, [remote_port])
        # A private URL is never persisted to receipt/log output. The viewer sees
        # it in its process argv; do not use this on an untrusted local account.
        url = f"http://127.0.0.1:{local[0]}/?token={token}"
        http = build_opener(ProxyHandler({}))
        with http.open(f"http://127.0.0.1:{local[0]}/healthz", timeout=5) as response:
            response.read(65536)
        viewer = session.start([s.replace("{url}", url) for s in viewer_command])
        session.receipt.update(state="running", tunnel_pid=tunnel.pid, viewer_pid=viewer.pid, local_port=local[0])
        session.save()
        print(json.dumps({"receipt": str(session.directory / "receipt.json")}), flush=True)
        return wait_viewer(viewer, [tunnel, lease])
    finally:
        ended.set()
        worker.join(timeout=1)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", required=True, help="machine-local JSON, outside this repository")
    parser.add_argument("--state-dir", default=str(Path.home() / ".local/state/remotekit-mobile"))
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("validate", help="validate local config without connecting")
    commands.add_parser("adb-tunnel", help="hold a private loopback ADB tunnel until Ctrl+C")
    adb = commands.add_parser("adb", help="run one adb command; output is saved in session.log")
    adb.add_argument("--serial")
    adb.add_argument("adb_args", nargs=argparse.REMAINDER)
    mirror = commands.add_parser("android-mirror")
    mirror.add_argument("--serial")
    mirror.add_argument("--view-only", action="store_true")
    mirror.add_argument("--headless", action="store_true")
    mirror.add_argument("--record")
    mirror.add_argument("--seconds", type=int)
    mirror.add_argument("--max-size", type=int, default=1600)
    mirror.add_argument("--max-fps", type=int, default=30)
    mirror.add_argument("--bit-rate", default="4M")
    commands.add_parser("iphone-mirror")
    args = parser.parse_args(argv)
    config = load_config(args.config)
    if args.command == "validate":
        print("Configuration valid; no connection attempted.")
        return 0
    if args.command == "android-mirror":
        if args.headless and not args.record:
            parser.error("--headless requires --record")
        if min(args.max_size, args.max_fps, args.seconds or 1) <= 0:
            parser.error("size, FPS and time limit must be positive")
    session = Session(args.state_dir, args.command)
    try:
        code = iphone(session, config, args) if args.command == "iphone-mirror" else android(session, config, args)
        session.receipt.update(state="closed" if code == 0 else "failed", exit_code=code)
        return code
    except KeyboardInterrupt:
        session.receipt.update(state="interrupted", exit_code=130)
        return 130
    except Exception as error:
        # Do not persist exception URLs, remote output, tokens or argv.
        session.receipt.update(state="failed", error_type=type(error).__name__)
        print(f"{type(error).__name__}: session failed; inspect {session.directory / 'session.log'}", file=sys.stderr)
        return 1
    finally:
        if not session.close():
            # Override an otherwise successful command when child cleanup is unproven.
            return 1


if __name__ == "__main__":
    raise SystemExit(main())
