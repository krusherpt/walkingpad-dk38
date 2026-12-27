#!/usr/bin/env python3
"""Integration tests for the HTTP bridge example plugin (stdlib only)."""

from __future__ import annotations

import json
import os
import select
import socket
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.error
import urllib.request
from pathlib import Path

BRIDGE = Path(__file__).with_name("http_bridge.py")


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class Bridge:
    def __init__(
        self, *extra: str, host: str | None = "127.0.0.1", env: dict | None = None
    ) -> None:
        self.port = free_port()
        args = [sys.executable, str(BRIDGE)]
        if host is not None:
            args += ["--host", host]
        args += ["--port", str(self.port), *extra]
        self.proc = subprocess.Popen(
            args,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
            env={**os.environ, **(env or {})},
        )
        self.base = f"http://127.0.0.1:{self.port}"
        self._wait_ready()

    def _wait_ready(self) -> None:
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise AssertionError(f"bridge exited: {self.proc.stderr.read()}")
            try:
                self.request("GET", "/")
                return
            except urllib.error.HTTPError:
                return  # any HTTP answer means the server is up (e.g. 401)
            except OSError:
                time.sleep(0.02)
        raise AssertionError("bridge did not start in time")

    def request(
        self, method: str, path: str, body: object | None = None, headers: dict | None = None
    ) -> tuple[int, dict]:
        data = None if body is None else json.dumps(body).encode()
        req = urllib.request.Request(
            self.base + path,
            data=data,
            method=method,
            headers={"Content-Type": "application/json", **(headers or {})},
        )
        try:
            with urllib.request.urlopen(req, timeout=2) as resp:
                return resp.status, json.loads(resp.read())
        except urllib.error.HTTPError as exc:
            try:
                payload = json.loads(exc.read())
            finally:
                exc.close()
            return exc.code, payload

    def send_host(self, msg: dict) -> None:
        assert self.proc.stdin is not None
        self.proc.stdin.write(json.dumps(msg) + "\n")
        self.proc.stdin.flush()

    def read_command(self, timeout: float = 2.0) -> dict:
        assert self.proc.stdout is not None
        ready, _, _ = select.select([self.proc.stdout], [], [], timeout)
        if not ready:
            raise AssertionError("no command line from bridge")
        return json.loads(self.proc.stdout.readline())

    def close(self) -> int:
        if self.proc.stdin and not self.proc.stdin.closed:
            self.proc.stdin.close()
        try:
            return self.proc.wait(timeout=3)
        finally:
            if self.proc.poll() is None:
                self.proc.kill()
                self.proc.wait()
            for stream in (self.proc.stdout, self.proc.stderr):
                if stream is not None and not stream.closed:
                    stream.close()


class HttpBridgeTests(unittest.TestCase):
    def test_loopback_read_only_and_clean_shutdown(self) -> None:
        bridge = Bridge()
        try:
            state = {
                "type": "state",
                "connected": True,
                "control_ready": False,
                "speed_mph": 2.0,
                "distance_mi": 0.71,
            }
            bridge.send_host(state)
            # Give stdin_loop a moment to store the state.
            deadline = time.monotonic() + 2.0
            while True:
                code, body = bridge.request("GET", "/activity")
                if code == 200 and body.get("speed_mph") == 2.0:
                    break
                if time.monotonic() > deadline:
                    self.fail(f"state not served: {code} {body}")
                time.sleep(0.02)
            self.assertEqual(body["distance_mi"], 0.71)

            code, body = bridge.request("POST", "/command", {"cmd": "stop"})
            self.assertEqual(code, 403)
            self.assertIn("control disabled", body["error"])

            code, _ = bridge.request("GET", "/missing")
            self.assertEqual(code, 404)
            self.assertEqual(bridge.close(), 0)
        finally:
            bridge.close()

    def test_token_auth_control_and_mph_conversion(self) -> None:
        token = "test-secret-token-123"
        bridge = Bridge("--token", token, "--allow-control")
        try:
            code, _ = bridge.request("GET", "/activity")
            self.assertEqual(code, 401)
            code, _ = bridge.request(
                "GET", "/activity", headers={"Authorization": "Bearer wrong"}
            )
            self.assertEqual(code, 401)

            auth = {"Authorization": f"Bearer {token}"}
            code, body = bridge.request("GET", "/", headers=auth)
            self.assertEqual(code, 200)
            self.assertTrue(body["auth_required"])
            self.assertTrue(body["control_enabled"])

            # X-Auth-Token is accepted too.
            code, _ = bridge.request("GET", "/activity", headers={"X-Auth-Token": token})
            self.assertEqual(code, 200)

            # Control needs host readiness, not just bridge --allow-control.
            code, body = bridge.request("POST", "/command", {"cmd": "pause"}, auth)
            self.assertEqual(code, 409)
            self.assertIn("not ready", body["error"])

            bridge.send_host({"type": "state", "connected": True, "control_ready": True})
            deadline = time.monotonic() + 2.0
            while True:
                code, _ = bridge.request("POST", "/command", {"cmd": "pause"}, auth)
                if code == 202:
                    break
                if time.monotonic() > deadline:
                    self.fail(f"control never became ready: {code}")
                time.sleep(0.02)
            self.assertEqual(bridge.read_command(), {"cmd": "pause"})

            # set_speed accepts mph and forwards km/h to the host protocol.
            code, body = bridge.request(
                "POST", "/command", {"cmd": "set_speed", "mph": 2.0}, auth
            )
            self.assertEqual(code, 202)
            self.assertEqual(body["forwarded"], {"cmd": "set_speed", "kmh": 3.219})
            self.assertEqual(bridge.read_command(), {"cmd": "set_speed", "kmh": 3.219})

            code, body = bridge.request(
                "POST", "/command", {"cmd": "set_speed", "kmh": "fast"}, auth
            )
            self.assertEqual(code, 400)
            code, body = bridge.request("POST", "/command", {"cmd": "launch"}, auth)
            self.assertEqual(code, 400)
            code, _ = bridge.request("POST", "/command", {"cmd": "stop"})
            self.assertEqual(code, 401)
        finally:
            bridge.close()

    def test_default_lan_bind_auto_generates_token(self) -> None:
        with tempfile.TemporaryDirectory() as config_home:
            env = {"XDG_CONFIG_HOME": config_home}
            bridge = Bridge(host=None, env=env)
            try:
                token_path = Path(config_home) / "walkingpad-dk38" / "bridge-token"
                self.assertTrue(token_path.exists())
                self.assertEqual(token_path.stat().st_mode & 0o777, 0o600)
                token = token_path.read_text().strip()
                self.assertGreaterEqual(len(token), 32)

                code, _ = bridge.request("GET", "/activity")
                self.assertEqual(code, 401)
                code, body = bridge.request(
                    "GET", "/", headers={"Authorization": f"Bearer {token}"}
                )
                self.assertEqual(code, 200)
                self.assertTrue(body["auth_required"])
            finally:
                bridge.close()

            # Restarting reuses the persistent token instead of replacing it.
            bridge = Bridge(host=None, env=env)
            try:
                self.assertEqual(token_path.read_text().strip(), token)
            finally:
                bridge.close()

    def test_sessions_endpoint_serves_completed_and_active(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            sessions_path = Path(tmp) / "sessions.jsonl"
            active_path = Path(tmp) / "active.json"
            legacy = {
                "started_at": "2026-12-25T07:00:00-05:00",
                "ended_at": "2026-12-25T07:10:00-05:00",
                "elapsed_s": 600,
                "distance_m": 800,
                "energy_kcal": 40,
                "avg_speed_kmh": 3.2,
                "max_speed_kmh": 3.2,
            }
            full = {
                "id": "wp-2",
                "profile_id": "alice",
                "activity": "treadmill walk",
                "started_at": "2026-12-25T08:00:00-05:00",
                "ended_at": "2026-12-25T08:20:00-05:00",
                "elapsed_s": 1200,
                "distance_m": 1600,
                "energy_kcal": 80,
                "avg_speed_kmh": 3.2,
                "max_speed_kmh": 3.4,
                "notes": "felt good",
                "tags": ["morning"],
            }
            sessions_path.write_text(json.dumps(legacy) + "\n" + json.dumps(full) + "\n")
            active_path.write_text(
                json.dumps(
                    {
                        "started_at": "2026-12-25T09:00:00-05:00",
                        "ended_at": "2026-12-25T09:02:00-05:00",
                        "elapsed_s": 120,
                        "distance_m": 100,
                        "energy_kcal": 5,
                        "max_speed_kmh": 3.2,
                    }
                )
            )
            bridge = Bridge("--sessions-file", str(sessions_path))
            try:
                code, body = bridge.request("GET", "/sessions")
                self.assertEqual(code, 200)
                self.assertEqual(body["count"], 2)
                first, second = body["sessions"]
                self.assertTrue(first["id"].startswith("wp-"))
                self.assertEqual(first["profile_id"], "default")
                self.assertEqual(first["activity"], "walking")
                self.assertEqual(first["notes"], "")
                self.assertEqual(second["id"], "wp-2")
                self.assertEqual(second["profile_id"], "alice")
                self.assertEqual(second["notes"], "felt good")
                self.assertEqual(second["tags"], ["morning"])

                self.assertIsNotNone(body["active"])
                self.assertTrue(body["active"]["in_progress"])
                self.assertTrue(body["active"]["id"].startswith("wp-"))
                self.assertEqual(body["active"]["profile_id"], "default")

                code, filtered = bridge.request(
                    "GET", "/sessions?since=2026-12-25T07:30:00-05:00"
                )
                self.assertEqual(code, 200)
                self.assertEqual(filtered["count"], 1)
                self.assertEqual(filtered["sessions"][0]["id"], "wp-2")
            finally:
                bridge.close()

    def test_token_file(self) -> None:
        with tempfile.NamedTemporaryFile("w", suffix=".token", delete=False) as handle:
            handle.write("file-token-456\n")
            token_path = handle.name
        bridge = Bridge("--token-file", token_path)
        try:
            code, _ = bridge.request("GET", "/activity")
            self.assertEqual(code, 401)
            code, _ = bridge.request(
                "GET", "/activity", headers={"Authorization": "Bearer file-token-456"}
            )
            self.assertEqual(code, 200)
        finally:
            Path(token_path).unlink(missing_ok=True)
            bridge.close()


if __name__ == "__main__":
    unittest.main()
