# Plugins (archived)

> Archived 2026-12-27: plugins are disabled by default; see
> `archive/plugins/README.md`. Paths below refer to the archived
> `archive/plugins/http-bridge/` example and the old default plugin directory.

`walkingpad-dk38` can run external programs that receive the live pad state and
can send control commands back. A plugin is any executable with a `plugin.json`
manifest; it does not need to be written in Rust.

```
plugins directory (default ~/.config/walkingpad-dk38/plugins (archived; explicit --plugin-dir required), or --plugin-dir)
  http-bridge/
    plugin.json
    http_bridge.py
```

## Manifest

`plugin.json`:

```json
{
  "name": "http-bridge",
  "description": "Serves live pad state over HTTP for a Galaxy Watch / LAN client",
  "enabled": true,
  "command": ["python3", "http_bridge.py", "--host", "0.0.0.0", "--port", "8787"],
  "env": {"OPTIONAL_VAR": "value"}
}
```

- `command` is executed with the manifest's directory as the working directory.
- `env` (optional) adds environment variables.
- `enabled` defaults to `true`.
- A plugin can also be a flat `<plugins-dir>/<name>.json` file.
- Plugin stderr is inherited from the host, so it shows up in the terminal.

## Protocol

Newline-delimited JSON (one JSON object per line, UTF-8).

### Host → plugin (plugin stdin)

On start:

```json
{"type":"hello","protocol":1,"app":"walkingpad-dk38","version":"0.1.0","plugin":"http-bridge"}
```

On change and every 5 s (heartbeat):

```json
{
  "type": "state",
  "connected": true,
  "connection": "connected",
  "control_ready": true,
  "speed_kmh": 3.2,
  "distance_m": 1330,
  "distance_km": 1.33,
  "elapsed_s": 1580,
  "energy_kcal": 92,
  "today_distance_m": 2450,
  "today_elapsed_s": 2100,
  "profile_id": "default",
  "target_speed_kmh": 3.2,
  "speed_range_kmh": [0.5, 4.0],
  "speed_mph": 2.0,
  "distance_mi": 0.83,
  "today_distance_mi": 1.52,
  "target_speed_mph": 2.0,
  "speed_range_mph": [0.3, 2.5],
  "timestamp_ms": 1766660000000
}
```

- `connection` is one of `disconnected`, `scanning`, `connecting`, `connected`, `reconnecting`.
- `distance_m`, `distance_km`, `distance_mi`, `elapsed_s`, `energy_kcal`, `speed_range_kmh` and `speed_range_mph` are `null` until the pad has provided them.
- `*_kmh` / `*_m` / `*_km` fields are the canonical SI values; `speed_mph`, `distance_mi`, `today_distance_mi`, `target_speed_mph` and `speed_range_mph` are the same values rounded for imperial display (the GUI/tray/Discord default).
- `today_distance_m` / `today_elapsed_s` are today's persisted totals (completed
  sessions in `~/.local/share/walkingpad-dk38/sessions.jsonl` plus the active
  session persisted in `active.json`, attributed to its last observation day).
- `profile_id` is the active profile stamped onto new walking sessions.
- `control_ready` is `true` when connected and belt control is enabled for this
  run (`--control` in headless mode, or the GUI). In the GUI the vendor link is
  engaged lazily on the first control command; on the tested ESLinker pad that
  handshake stops/resets the current belt session. With `--no-control` (and the
  default headless service) `control_ready` is `false` and control commands are
  ignored.

On host shutdown:

```json
{"type":"goodbye"}
```

### Plugin → host (plugin stdout)

One JSON object per line. Unknown or invalid lines are logged and ignored.

| Command | Effect |
| --- | --- |
| `{"cmd":"start"}` (or `"resume"`) | FTMS Start/Resume |
| `{"cmd":"pause"}` | FTMS Pause |
| `{"cmd":"stop"}` | FTMS Stop |
| `{"cmd":"set_speed","kmh":3.2}` | Set target speed (clamped to the pad's supported range) |
| `{"cmd":"log","message":"connected to watch"}` | Show a short status message next to the plugin in the GUI |

Plugins are restarted automatically when they exit (2 s, 5 s, then 15 s
backoff, up to 10 restarts). On shutdown the host sends `goodbye` and kills the
plugin process.

## Example: HTTP bridge for Samsung Galaxy Watch

`archive/plugins/http-bridge/` is a standard-library Python plugin that serves
the latest state snapshot over HTTP so a watch (or phone) on the same network
can poll it:

```sh
# Default LAN bridge: binds 0.0.0.0, read-only, auto-creates a bearer token
# at ~/.config/walkingpad-dk38/bridge-token (mode 600) on first start.
./target/release/walkingpad-dk38 --plugin-dir archive/plugins
cat ~/.config/walkingpad-dk38/bridge-token
curl -H "Authorization: Bearer $(cat ~/.config/walkingpad-dk38/bridge-token)" \
  http://<desktop-ip>:8787/activity

# Localhost-only bridge, no auth needed:
python3 archive/plugins/http-bridge/http_bridge.py --host 127.0.0.1 --port 8787
curl http://127.0.0.1:8787/activity

# Explicit token (or WALKINGPAD_BRIDGE_TOKEN / --token-file):
python3 archive/plugins/http-bridge/http_bridge.py \
  --host 0.0.0.0 --port 8787 \
  --token-file ~/.config/walkingpad-dk38/bridge-token
```

Security defaults:

- The bridge binds all interfaces (`0.0.0.0`) by default so a watch/phone on
  the same Wi-Fi can reach it. Use `--host 127.0.0.1` for localhost only.
- When binding non-loopback without `--token`, `--token-file` or
  `WALKINGPAD_BRIDGE_TOKEN`, it loads (or generates with mode 600)
  `~/.config/walkingpad-dk38/bridge-token` and requires that bearer token on
  every request: `Authorization: Bearer <token>` or `X-Auth-Token: <token>`.
  `--insecure` disables auth on a LAN bind (not recommended).
- Request bodies are limited to 64 KiB; `set_speed` accepts `kmh` or `mph`
  (validated 0.1–10 km/h) and forwards canonical `kmh` to the host.
- `POST /command` is only available with `--allow-control`, and returns `409`
  unless the host state reports `control_ready` (connected with belt control
  enabled; the headless service is read-only by default).

Endpoints:

- `GET /activity` – latest JSON state.
- `GET /sessions` – completed sessions from `sessions.jsonl` plus the
  in-progress session under `active`; supports `?since=<rfc3339>` (filters by
  `ended_at`). Each session includes `id`, `profile_id`, `activity`, `notes`,
  `tags`, timestamps, duration, distance, energy and avg/max speed. This is the
  endpoint used by the Health Connect companion.
- `POST /command` (only with `--allow-control` and host `control_ready`) –
  forward `{"cmd":"pause"}`, `{"cmd":"set_speed","kmh":3.0}` (or `"mph":2.0`),
  etc. to the host.

For a Galaxy Watch (Wear OS) app, point a tiny HTTP client at
`http://<desktop-lan-ip>:8787/activity` every 2–5 seconds with
`Authorization: Bearer <token>` (read the token from
`~/.config/walkingpad-dk38/bridge-token`). Wear OS supports
`HttpURLConnection`/OkHttp over Wi-Fi; the watch and PC must be on the same
network. Read `speed_mph`, `distance_mi`, `elapsed_s`, `today_distance_mi`,
`energy_kcal`, `connected` and `control_ready`; format `elapsed_s` as
`H:MM:SS`. A future plugin can replace the HTTP bridge with a direct Bluetooth
or phone-bridge transport - the host treats all plugins identically.

Samsung Health integration: Samsung Health syncs bidirectionally with Android
Health Connect, so the companion app in `android/health-connect-sync/` writes
`ExerciseSessionRecord`, `DistanceRecord` and `TotalCaloriesBurnedRecord` from
`GET /sessions` into Health Connect; Samsung Health retrieves them. See
`android/health-connect-sync/README.md`.

Run the bridge integration tests with:

```sh
python3 -m unittest discover -s archive/plugins/http-bridge -p 'test_*.py'
```

## Notes

- Deduplicate plugin names; only the first matching manifest is started.
- Plugins share the host process lifetime; write files next to your plugin or
  use `env` for configuration. Do not print anything except protocol lines to
  stdout - use stderr for debugging.
