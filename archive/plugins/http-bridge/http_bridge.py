#!/usr/bin/env python3
"""WalkingPad DK-38 example plugin: expose live pad state over HTTP.

Reads the host's newline-delimited JSON state stream on stdin and serves the
latest snapshot at http://<host>:<port>/activity. Designed to be polled by a
Samsung Galaxy Watch (Wear OS) app or any LAN client.

Security defaults:
  * binds to all interfaces (0.0.0.0) so a watch/phone on the same Wi-Fi can
    reach it; pass --host 127.0.0.1 for a localhost-only bridge;
  * when binding non-loopback without an explicit token, a random token is
    loaded from (or generated at) `~/.config/walkingpad-dk38/bridge-token`
    (mode 600) unless --insecure is explicitly passed;
  * when a token is configured, every request must send
    `Authorization: Bearer <token>` (or `X-Auth-Token: <token>`).

Optional: pass --allow-control to enable POST /command with body
{"cmd":"start"} / {"cmd":"pause"} / {"cmd":"stop"} / {"cmd":"set_speed","kmh":3.2}
(or "mph":2.0). Control commands are only forwarded when the host reports
control_ready (connected + belt control enabled).

Standard library only; exits when the host closes stdin.
"""

from __future__ import annotations

import argparse
import hmac
import ipaddress
import json
import math
import os
import secrets
import sys
import threading
from datetime import datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from urllib.parse import parse_qs, urlsplit

MAX_BODY_BYTES = 64 * 1024
KM_PER_MILE = 1.609344
ALLOWED_COMMANDS = {"start", "resume", "pause", "stop", "set_speed"}

_lock = threading.Lock()
_state: dict[str, Any] = {"type": "state", "connected": False}
_stdout_lock = threading.Lock()
_allow_control = False
_token: str | None = None
_server: ThreadingHTTPServer | None = None
_sessions_path: Path | None = None


def send_command(payload: dict[str, Any]) -> None:
    """Forward a control command to the host as one JSON line on stdout."""
    line = json.dumps(payload, separators=(",", ":"))
    with _stdout_lock:
        sys.stdout.write(line + "\n")
        sys.stdout.flush()


def default_sessions_path() -> Path:
    base = Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local" / "share")
    return base / "walkingpad-dk38" / "sessions.jsonl"


def parse_rfc3339(value: Any) -> datetime | None:
    if not isinstance(value, str) or not value:
        return None
    try:
        return datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        return None


def derive_session_id(record: dict[str, Any]) -> str:
    if record.get("id"):
        return str(record["id"])
    started = parse_rfc3339(record.get("started_at"))
    if started is not None:
        return f"wp-{int(started.timestamp() * 1000)}"
    return f"wp-{record.get('started_at', '')}"


def normalize_session(record: dict[str, Any]) -> dict[str, Any]:
    record["id"] = derive_session_id(record)
    record.setdefault("profile_id", "default")
    record.setdefault("activity", "walking")
    record.setdefault("notes", "")
    record.setdefault("tags", [])
    return record


def load_session_file(path: Path, since: str | None = None) -> list[dict[str, Any]]:
    """Load completed sessions from the host's sessions.jsonl (newest last)."""
    try:
        raw = path.read_text()
    except OSError:
        return []
    since_dt = parse_rfc3339(since) if since else None
    sessions: list[dict[str, Any]] = []
    for line in raw.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            record = json.loads(line)
        except json.JSONDecodeError:
            continue
        if not isinstance(record, dict):
            continue
        normalize_session(record)
        if since_dt is not None:
            ended = parse_rfc3339(record.get("ended_at"))
            if ended is not None and ended < since_dt:
                continue
        sessions.append(record)

    def sort_key(record: dict[str, Any]) -> float:
        started = parse_rfc3339(record.get("started_at"))
        return started.timestamp() if started is not None else 0.0

    sessions.sort(key=sort_key)
    return sessions


def load_active_session(path: Path) -> dict[str, Any] | None:
    active_path = path.with_name("active.json")
    try:
        record = json.loads(active_path.read_text())
    except (OSError, json.JSONDecodeError):
        return None
    if not isinstance(record, dict):
        return None
    normalize_session(record)
    record["in_progress"] = True
    return record


def is_loopback(host: str) -> bool:
    if host.lower() == "localhost":
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


def authorized(header_value: str | None, token: str | None) -> bool:
    """Return True when `header_value` carries `token` (or auth is disabled)."""
    if token is None:
        return True
    if not header_value:
        return False
    candidate = header_value.strip()
    if candidate.lower().startswith("bearer "):
        candidate = candidate[7:].strip()
    return hmac.compare_digest(candidate, token)


def _finite_number(value: Any) -> bool:
    return (
        isinstance(value, (int, float))
        and not isinstance(value, bool)
        and math.isfinite(value)
    )


def validate_command(payload: Any) -> tuple[dict[str, Any] | None, str | None]:
    """Validate and normalize a POST /command body for the host protocol."""
    if not isinstance(payload, dict):
        return None, "body must be a JSON object"
    cmd = payload.get("cmd")
    if cmd not in ALLOWED_COMMANDS:
        return None, f"unknown cmd; allowed: {sorted(ALLOWED_COMMANDS)}"
    if cmd == "set_speed":
        kmh = payload.get("kmh")
        mph = payload.get("mph")
        if _finite_number(kmh):
            speed_kmh = float(kmh)
        elif _finite_number(mph):
            speed_kmh = float(mph) * KM_PER_MILE
        else:
            return None, "set_speed requires numeric kmh or mph"
        if not 0.1 <= speed_kmh <= 10.0:
            return None, "speed must be between 0.1 and 10 km/h (0.06–6.2 mph)"
        return {"cmd": "set_speed", "kmh": round(speed_kmh, 3)}, None
    return {"cmd": cmd}, None


def default_token_path() -> Path:
    base = Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config")
    return base / "walkingpad-dk38" / "bridge-token"


def load_or_create_token(path: Path) -> str:
    """Read the persistent LAN token, generating one with mode 600 if absent."""
    try:
        token = path.read_text().strip()
        if token:
            return token
    except FileNotFoundError:
        pass
    except OSError as exc:
        raise SystemExit(f"[http-bridge] cannot read token file {path}: {exc}") from exc
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        token = secrets.token_hex(24)
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w") as handle:
            handle.write(token + "\n")
    except OSError as exc:
        raise SystemExit(f"[http-bridge] cannot create token file {path}: {exc}") from exc
    print(
        f"[http-bridge] generated LAN token at {path} (mode 600)",
        file=sys.stderr,
        flush=True,
    )
    return token


def resolve_token(args: argparse.Namespace) -> str | None:
    if args.token:
        token = args.token
    elif args.token_file:
        try:
            token = Path(args.token_file).expanduser().read_text().strip()
        except OSError as exc:
            raise SystemExit(f"[http-bridge] cannot read token file: {exc}") from exc
        if not token:
            raise SystemExit(f"[http-bridge] token file is empty: {args.token_file}")
    else:
        token = os.environ.get("WALKINGPAD_BRIDGE_TOKEN", "")
    token = token.strip()
    return token or None


class Handler(BaseHTTPRequestHandler):
    server_version = "walkingpad-dk38-http-bridge/0.2"

    def log_message(self, fmt: str, *args: Any) -> None:  # keep stderr for real errors
        return

    def _authorized(self) -> bool:
        if _token is None:
            return True
        return authorized(self.headers.get("Authorization"), _token) or authorized(
            self.headers.get("X-Auth-Token"), _token
        )

    def _json(self, code: int, payload: dict[str, Any]) -> None:
        body = json.dumps(payload, separators=(",", ":")).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Access-Control-Allow-Origin", "*")
        self.send_header("Cache-Control", "no-store")
        if code == 401:
            self.send_header("WWW-Authenticate", 'Bearer realm="walkingpad-dk38"')
        self.end_headers()
        self.wfile.write(body)

    def _reject_unauthorized(self) -> None:
        self._json(401, {"error": "unauthorized"})

    def do_GET(self) -> None:
        if not self._authorized():
            self._reject_unauthorized()
            return
        parsed = urlsplit(self.path)
        path = parsed.path
        query = parse_qs(parsed.query)
        if path == "/activity":
            with _lock:
                snapshot = dict(_state)
            self._json(200, snapshot)
        elif path == "/sessions":
            sessions_path = _sessions_path or default_sessions_path()
            since = query.get("since", [None])[0]
            sessions = load_session_file(sessions_path, since)
            active = load_active_session(sessions_path)
            self._json(
                200,
                {
                    "sessions": sessions,
                    "count": len(sessions),
                    "active": active,
                },
            )
        elif path == "/":
            self._json(
                200,
                {
                    "name": "walkingpad-dk38 http-bridge",
                    "control_enabled": _allow_control,
                    "auth_required": _token is not None,
                    "endpoints": {
                        "GET /activity": "latest pad state (SI: speed_kmh, distance_m, distance_km, elapsed_s, energy_kcal, today_distance_m, today_elapsed_s; imperial: speed_mph, distance_mi, today_distance_mi)",
                        "GET /sessions": "completed walking sessions (sessions.jsonl) plus the active session; optional ?since=<rfc3339>; intended for Health Connect / Samsung Health sync",
                        "POST /command": "forward a control command (only with --allow-control and control_ready)",
                    },
                },
            )
        else:
            self._json(404, {"error": "not found"})

    def do_OPTIONS(self) -> None:
        self.send_response(204)
        self.send_header("Access-Control-Allow-Origin", "*")
        self.send_header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
        self.send_header(
            "Access-Control-Allow-Headers", "Content-Type, Authorization, X-Auth-Token"
        )
        self.end_headers()

    def do_POST(self) -> None:
        if not self._authorized():
            self._reject_unauthorized()
            return
        if not _allow_control:
            self._json(403, {"error": "control disabled; start plugin with --allow-control"})
            return
        if self.path.split("?", 1)[0] != "/command":
            self._json(404, {"error": "not found"})
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            self._json(400, {"error": "invalid Content-Length"})
            return
        if length < 0 or length > MAX_BODY_BYTES:
            self._json(413, {"error": "request body too large"})
            return
        try:
            payload = json.loads(self.rfile.read(length) or b"{}")
        except (ValueError, json.JSONDecodeError):
            self._json(400, {"error": "invalid json body"})
            return
        command, error = validate_command(payload)
        if error is not None or command is None:
            self._json(400, {"error": error or "invalid command"})
            return
        with _lock:
            ready = bool(_state.get("control_ready"))
        if not ready:
            self._json(
                409,
                {
                    "error": "pad is not ready for control; host must be connected with belt control enabled"
                },
            )
            return
        send_command(command)
        self._json(202, {"forwarded": command})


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
        if not isinstance(msg, dict):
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
    # Host closed stdin or sent goodbye -> shut the HTTP server down cleanly.
    srv = _server
    if srv is not None:
        srv.shutdown()


def main() -> int:
    global _allow_control, _token, _server, _sessions_path
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--host",
        default="0.0.0.0",
        help="bind address (default 0.0.0.0 for LAN; use 127.0.0.1 for localhost only)",
    )
    parser.add_argument("--port", type=int, default=8787)
    parser.add_argument(
        "--sessions-file",
        default="",
        help="sessions.jsonl path served at /sessions (default ~/.local/share/walkingpad-dk38/sessions.jsonl)",
    )
    parser.add_argument("--token", default="", help="require this bearer token")
    parser.add_argument(
        "--token-file", default="", help="read the bearer token from a file"
    )
    parser.add_argument(
        "--insecure",
        action="store_true",
        help="allow a non-loopback bind without a token (not recommended)",
    )
    parser.add_argument(
        "--allow-control",
        action="store_true",
        help="enable POST /command (start/pause/stop/set_speed) from clients",
    )
    args = parser.parse_args()
    _allow_control = args.allow_control
    _sessions_path = (
        Path(args.sessions_file).expanduser() if args.sessions_file else default_sessions_path()
    )
    _token = resolve_token(args)
    token_path: Path | None = None
    if _token is None and not is_loopback(args.host) and not args.insecure:
        token_path = default_token_path()
        _token = load_or_create_token(token_path)

    httpd = ThreadingHTTPServer((args.host, args.port), Handler)
    httpd.daemon_threads = True
    _server = httpd
    threading.Thread(target=stdin_loop, daemon=True).start()
    if token_path is not None:
        auth = f"token required ({token_path})"
    elif _token is not None:
        auth = "token required"
    elif not is_loopback(args.host):
        auth = "no auth (--insecure LAN bind!)"
    else:
        auth = "no auth (loopback only)"
    print(
        f"[http-bridge] listening on http://{args.host}:{args.port}/activity "
        f"(control {'enabled' if args.allow_control else 'disabled'}, {auth})",
        file=sys.stderr,
        flush=True,
    )
    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        httpd.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
