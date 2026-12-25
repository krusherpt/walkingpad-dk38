#!/usr/bin/env python3
"""WalkingPad DK-38 example plugin: expose live pad state over HTTP.

Reads the host's newline-delimited JSON state stream on stdin and serves the
latest snapshot at http://<host>:<port>/activity. Designed to be polled by a
Samsung Galaxy Watch (Wear OS) app or any LAN client.

Optional: pass --allow-control to enable POST /command with body
{"cmd":"start"} / {"cmd":"pause"} / {"cmd":"stop"} / {"cmd":"set_speed","kmh":3.2}.

Standard library only; exits when the host closes stdin.
"""

from __future__ import annotations

import argparse
import json
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

_lock = threading.Lock()
_state: dict = {"type": "state", "connected": False}
_stdout_lock = threading.Lock()
_allow_control = False

ALLOWED_COMMANDS = {"start", "resume", "pause", "stop", "set_speed"}


def send_command(payload: dict) -> None:
    """Forward a control command to the host as one JSON line on stdout."""
    line = json.dumps(payload, separators=(",", ":"))
    with _stdout_lock:
        sys.stdout.write(line + "\n")
        sys.stdout.flush()


def stdin_loop() -> None:
    global _state
    for raw in sys.stdin:
        raw = raw.strip()
        if not raw:
            continue
        try:
            msg = json.loads(raw)
        except json.JSONDecodeError as exc:
            print(f"[http-bridge] bad host json: {exc}", file=sys.stderr, flush=True)
            continue
        kind = msg.get("type")
        if kind == "state":
            with _lock:
                _state = msg
        elif kind == "hello":
            print(
                f"[http-bridge] host {msg.get('app')} {msg.get('version')} protocol {msg.get('protocol')}",
                file=sys.stderr,
                flush=True,
            )
        elif kind == "goodbye":
            break
    # Host closed stdin -> shut down cleanly.
    sys.exit(0)


class Handler(BaseHTTPRequestHandler):
    server_version = "walkingpad-dk38-http-bridge/0.1"

    def log_message(self, fmt: str, *args) -> None:  # keep stderr for real errors
        return

    def _json(self, code: int, payload: dict) -> None:
        body = json.dumps(payload, separators=(",", ":")).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Access-Control-Allow-Origin", "*")
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self) -> None:
        path = self.path.split("?", 1)[0]
        if path == "/activity":
            with _lock:
                snapshot = dict(_state)
            self._json(200, snapshot)
        elif path == "/":
            self._json(
                200,
                {
                    "name": "walkingpad-dk38 http-bridge",
                    "endpoints": {
                        "GET /activity": "latest pad state (SI: speed_kmh, distance_m, distance_km, elapsed_s, energy_kcal, today_distance_m, today_elapsed_s; imperial: speed_mph, distance_mi, today_distance_mi)",
                        "POST /command": "forward a control command (only with --allow-control)",
                    },
                },
            )
        else:
            self._json(404, {"error": "not found"})

    def do_OPTIONS(self) -> None:
        self.send_response(204)
        self.send_header("Access-Control-Allow-Origin", "*")
        self.send_header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
        self.send_header("Access-Control-Allow-Headers", "Content-Type")
        self.end_headers()

    def do_POST(self) -> None:
        if not _allow_control:
            self._json(403, {"error": "control disabled; start plugin with --allow-control"})
            return
        if self.path.split("?", 1)[0] != "/command":
            self._json(404, {"error": "not found"})
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
            payload = json.loads(self.rfile.read(length) or b"{}")
        except (ValueError, json.JSONDecodeError):
            self._json(400, {"error": "invalid json body"})
            return
        cmd = payload.get("cmd")
        if cmd not in ALLOWED_COMMANDS:
            self._json(400, {"error": f"unknown cmd; allowed: {sorted(ALLOWED_COMMANDS)}"})
            return
        if cmd == "set_speed" and not isinstance(payload.get("kmh"), (int, float)):
            self._json(400, {"error": "set_speed requires numeric kmh"})
            return
        send_command(payload)
        self._json(202, {"forwarded": payload})


def main() -> int:
    global _allow_control
    parser = argparse.ArgumentParser()
    parser.add_argument("--host", default="0.0.0.0")
    parser.add_argument("--port", type=int, default=8787)
    parser.add_argument(
        "--allow-control",
        action="store_true",
        help="enable POST /command (start/pause/stop/set_speed) from LAN clients",
    )
    args = parser.parse_args()
    _allow_control = args.allow_control

    threading.Thread(target=stdin_loop, daemon=True).start()
    httpd = ThreadingHTTPServer((args.host, args.port), Handler)
    print(
        f"[http-bridge] listening on http://{args.host}:{args.port}/activity "
        f"(control {'enabled' if args.allow_control else 'disabled'})",
        file=sys.stderr,
        flush=True,
    )
    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        pass
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
