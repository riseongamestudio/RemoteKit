"""Offline contract tests: no SSH, ADB, remote host or device is contacted."""
import argparse
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import remotekit_mobile as mobile


class FakeChild:
    def __init__(self, output=b"", running=True):
        self.stdout = io.BytesIO(output)
        self.stdin = io.BytesIO()
        self.running = running
        self.terminated = 0
        self.pid = 123
        self.returncode = None if running else 0

    def poll(self):
        return self.returncode

    def terminate(self):
        self.terminated += 1
        self.running = False
        self.returncode = 0

    def wait(self, timeout=None):
        if self.running:
            raise mobile.subprocess.TimeoutExpired("fake", timeout)
        return self.returncode


class Tests(unittest.TestCase):
    def test_config_rejects_ssh_option_injection(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "config.json"
            for host in ("-oProxyCommand=whoami", "host\n-oProxyCommand=x", "host with space"):
                path.write_text(json.dumps({"ssh_host": host}), encoding="utf-8")
                with self.assertRaises(ValueError):
                    mobile.load_config(path)
            path.write_text(json.dumps({"ssh_host": "user@mobile-host"}), encoding="utf-8")
            self.assertEqual(mobile.load_config(path)["remote_adb_port"], 5037)

    def test_forward_is_loopback_and_pinned(self):
        argv = mobile.forward_command({"ssh": "ssh", "ssh_host": "host"}, [(1234, 5037), (1235, 35000)])
        self.assertIn("StrictHostKeyChecking=yes", argv)
        self.assertIn("ExitOnForwardFailure=yes", argv)
        self.assertIn("127.0.0.1:1234:127.0.0.1:5037", argv)
        self.assertIn("127.0.0.1:1235:127.0.0.1:35000", argv)
        self.assertEqual(argv[-1], "host")

    def test_ports_are_strict(self):
        for value in (0, 65536, -1, True, "5037"):
            with self.assertRaises(ValueError):
                mobile.port(value)

    def test_validate_never_starts_process(self):
        path = Path(__file__).with_name("config.example.json")
        with patch.object(mobile.subprocess, "Popen", side_effect=AssertionError("no process allowed")):
            self.assertEqual(mobile.main(["--config", str(path), "validate"]), 0)

    def test_handshake_rejects_oversized_message(self):
        with self.assertRaises(ValueError):
            mobile.handshake(FakeChild(b"x" * 65537))
        self.assertEqual(mobile.handshake(FakeChild(b'{"port":1234}\n'))["port"], 1234)

    def test_cleanup_only_retained_child(self):
        owned = FakeChild()
        other = FakeChild()
        mobile.stop_owned(owned)
        self.assertEqual(owned.terminated, 1)
        self.assertEqual(other.terminated, 0)

    def test_session_receipt_and_logs_remain_outside_source(self):
        with tempfile.TemporaryDirectory() as tmp:
            session = mobile.Session(tmp, "test")
            session.receipt["state"] = "closed"
            session.close()
            saved = json.loads((session.directory / "receipt.json").read_text(encoding="utf-8"))
            self.assertTrue(saved["owned_processes_terminal"])
            self.assertEqual(saved["state"], "closed")

    def test_dead_transport_does_not_replay_viewer(self):
        with patch.object(mobile.subprocess, "Popen", side_effect=AssertionError("no retry")):
            with self.assertRaises(ConnectionError):
                mobile.wait_viewer(FakeChild(), [FakeChild(running=False)])

    def test_cleanup_failure_still_closes_other_owned_children(self):
        with tempfile.TemporaryDirectory() as tmp:
            session = mobile.Session(tmp, "test")
            good, bad = FakeChild(), FakeChild()
            session.children = [good, bad]
            original = mobile.stop_owned
            def fail_one(child):
                if child is bad:
                    raise OSError("fake permission failure")
                original(child)
            with patch.object(mobile, "stop_owned", side_effect=fail_one):
                self.assertFalse(session.close())
            saved = json.loads((session.directory / "receipt.json").read_text(encoding="utf-8"))
            self.assertFalse(saved["owned_processes_terminal"])
            self.assertEqual(saved["state"], "cleanup_failed")
            self.assertEqual(good.terminated, 1)

    def test_mirror_command_uses_private_ports_and_readonly_recording(self):
        class FakeSession:
            directory = Path("fake-session")
            receipt = {}
            def save(self):
                pass
            def start(self, command, lease=False, **kwargs):
                if lease:
                    return FakeChild(b'{"port":35001,"session":"fake-session"}\n')
                self.command, self.env = command, kwargs["env"]
                return FakeChild(running=False)
        session = FakeSession()
        args = argparse.Namespace(command="android-mirror", serial="test-device", headless=True,
                                  view_only=False, record="capture.mkv", seconds=10, max_size=800,
                                  max_fps=24, bit_rate="1M")
        config = {"ssh": "ssh", "ssh_host": "host", "adb": "adb", "scrcpy": "scrcpy", "remote_adb_port": 5037}
        with patch.object(mobile, "start_forward", return_value=(FakeChild(), [12345, 12346])):
            self.assertEqual(mobile.android(session, config, args), 0)
        for option in ("--port=35001", "--tunnel-port=12346", "--no-control", "--no-window", "--time-limit=10"):
            self.assertIn(option, session.command)
        self.assertEqual(session.env["ADB_SERVER_SOCKET"], "tcp:127.0.0.1:12345")

    def test_android_explicit_endpoint_and_no_server_stop(self):
        class FakeSession:
            def __init__(self):
                self.receipt = {}
                self.directory = Path("fake-session")
                self.commands = []
            def save(self):
                pass
            def start(self, command, **kwargs):
                self.commands.append((command, kwargs))
                return FakeChild(running=False)
        session = FakeSession()
        config = {"adb": "adb", "remote_adb_port": 5037}
        args = argparse.Namespace(command="adb", serial="test-device", adb_args=["--", "get-state"])
        with patch.object(mobile, "start_forward", return_value=(FakeChild(), [12345])):
            self.assertEqual(mobile.android(session, config, args), 0)
        self.assertEqual(session.commands[0][0], ["adb", "-H", "127.0.0.1", "-P", "12345", "-s", "test-device", "get-state"])
        for argv in (["kill-server"], ["-P", "5037", "devices"]):
            args.adb_args = argv
            with patch.object(mobile, "start_forward", return_value=(FakeChild(), [12345])):
                with self.assertRaises(ValueError):
                    mobile.android(session, config, args)


if __name__ == "__main__":
    unittest.main()
