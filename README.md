<img src="assets/logo.png" alt="WalkingPad DK-38 logo" width="144" align="right" />

# WalkingPad DK-38 controller

Rust controller GUI + headless tracker for the **Lichico DK-38AB-2** walking pad
(advertises as `ESLinker-XXXXXX`, manufacturer `YIJIAN`).

- Live telemetry over Bluetooth **FTMS** (speed, distance, elapsed time, energy)
- Belt controls: Start/Resume, Pause, Stop, target speed
- **Discord Rich Presence**: current speed, distance and session timer
- External **plugin system archived for now** (`archive/plugins/`, disabled by default)
- **Session history** (JSONL) and live "Today" distance/time totals
- **Profiles + history GUI**: separate profiles (weight/height/age/sex, daily
  goals), per-profile stats, editable session activity/notes, searchable
  history, and persisted active-session tracking across restarts
- **Samsung Health integration** via Android Health Connect: companion Android
  app (`android/health-connect-sync/`) syncs completed sessions to Health
  Connect, which Samsung Health syncs bidirectionally
- **Imperial display** (mph, miles, min/mi) in the GUI, tray, Discord, CLI and
  event log, matching the pad's native units; JSON/state snapshots include both
  SI and imperial fields
- Single binary for Linux (egui GUI + `--headless` mode), custom window icon and a
  **system tray** (show/hide, start/pause/stop, quit)

![WalkingPad DK-38 controller GUI](docs/screenshot.png)

## Status

- Live telemetry (speed, distance, elapsed time, energy) and Discord Rich
  Presence: verified on the tested Lichico DK-38AB-2 (firmware 2.4.9).
- egui GUI: verified on the same unit (Dashboard, History and Profiles views).
- Plugin host and HTTP bridge example: archived and disabled for now; no plugin
  is loaded at startup. The HTTP bridge previously caused a port conflict when
  the GUI and headless tracker ran together.
- Belt controls (Start/Pause/Stop/Set speed): implemented over the ESLinker
  vendor service (FFF1/FFF2, the same protocol the Besyfit app uses), with
  **2.0 mph** as the default target speed. Handshake/unlock, Start, Pause,
  Resume and Stop were verified live on an unoccupied pad: Start ramps up after
  the pad countdown, Pause/Stop bring the belt to 0 mph (about 6 s
  deceleration) and the vendor link stays engaged between commands. The first
  command in a session still triggers the handshake, which stops/resets the
  belt session, so use it on an idle pad. The FTMS Control Point path is kept
  for other FTMS pads without the vendor service. See **Control protocol
  notes** below.
- Session history (JSONL), today totals and vendor-speed metric integration:
  verified live. Once the vendor link is active the pad stops FTMS telemetry,
  so distance/time/energy are integrated on the BLE tick (0.2 s) from the
  running target/real speed instead of waiting for `0xE0` frames; Start, wait,
  and Stop kept accumulating correctly and `active.json` retained the session.
  Stale FTMS treadmill notifications are ignored in vendor mode so they cannot
  reset the counters.
- Session continuity across controls: on first vendor handshake the app seeds
  its vendor counters from the pre-control FTMS session instead of resetting,
  and repeated Start/Stop cycles continue the same active session/today total
  (verified live: elapsed/distance continued 11→14 s / 9→12 m across Stop/Start
  without splitting history). Stop/Pause repeat the zero-speed vendor frame
  three times for reliable belt shutdown.
- GUI as daemon client: verified live — GUI connected to
  `$XDG_RUNTIME_DIR/walkingpad-dk38.sock`, displayed daemon telemetry, and the
  daemon stayed active while the GUI was open; IPC Start/Stop test left
  tracking intact.
- Profiles, History/Profiles GUI views and session notes/activity editing:
  verified live in the GUI (dashboard, profiles and history views captured).
- Android Health Connect companion (`android/health-connect-sync/`): Kotlin
  source and setup docs; debug APK builds successfully in GitHub Actions CI
  (`android` job, artifact `walkingpad-health-sync-debug`). Not built locally
  because this workstation has no Android SDK. Samsung Health's Health Connect
  sync path is documented in that folder's README. Its `/sessions` source (the
  HTTP bridge) is archived with the plugin system, so the sync path is paused
  until the bridge is re-enabled.

> [!IMPORTANT]
> ## AI use disclaimer
>
> This repository was created with **AI assistance** (AI coding agents and
> assistant tools). Code, documentation and the protocol notes below were
> produced or edited by AI and have not been independently audited line by
> line by a human. They are provided **as-is, without warranty**; use at your
> own risk.
>
> The control features drive a **motorized belt**. Only use them when you can
> safely stop the pad by hand, keep clear of the belt while testing, and
> verify the behaviour on your own unit before trusting it. Protocol details
> are partly based on inspecting the public Besyfit Android app (`com.besy.fit`)
> and community reverse-engineering; firmware revisions can differ.

## Tested hardware

| Item | Value observed on the tested unit |
| --- | --- |
| Pad | Lichico DK-38AB-2 ("Portable Walkingpad") |
| BLE name | `ESLinker-C5B365` |
| Manufacturer / model | `YIJIAN` / `42AN` |
| Firmware / software | `2.4.9` / `V1.0.0` |
| Speed range | Vendor control: 0.5–4.0 mph (0.1 mph steps); FTMS 2AD4 reports 0.5–4.0 km/h |
| FTMS service | `00001826-0000-1000-8000-00805f9b34fb` |
| Treadmill Data | `00002acd-…` (notify) |
| Training Status | `00002ad3-…` (read/notify) — `0x0d` = manual mode |
| Supported Speed Range | `00002ad4-…` (read) |
| Control Point | `00002ad9-…` (write/indicate) |
| Fitness Machine Status | `00002ada-…` (notify) |
| Vendor unlock | `d18d2c10-c44c-11e8-a355-529269fb1459` (write, inside FTMS) |
| Vendor service | `0000fff0-…` with `fff1` notify / `fff2` write |
| Manufacturer data | `01 05 00 ff ff` (Huawei FTMS marker) |

Other ESLinker / YIJIAN FTMS walking pads may work; other vendors are untested.

## How it works

```mermaid
flowchart LR
  P[Walking pad<br/>ESLinker FTMS] -- 2ACC / 2AD4 / 2ACD / 2AD3 / 2ADA --> B[BLE task]
  B -- FFF2 handshake + speed frames --> P
  B --> S[(PadState in daemon)]
  S --> D[Discord IPC SET_ACTIVITY]
  S --> H[Session history/profiles]
  S <-- Unix socket IPC --> G[egui GUI client]
```

The **`walkingpad-dk38.service` daemon** (`--headless --control`) owns the only
BLE connection, belt control, Discord activity, history recorder and IPC
server (`$XDG_RUNTIME_DIR/walkingpad-dk38.sock`). The **GUI is a client**: it
streams state snapshots from the daemon and sends Start/Pause/Stop/set-speed,
connect/disconnect and Discord/profile settings over IPC. Starting or closing
the GUI never restarts BLE or interrupts tracking; if the service is not
running when the GUI opens, the GUI starts it.

- **BLE** (`src/ble.rs`): scans for the configured name/MAC, connects, subscribes
  to `2ACD`/`2AD3`/`2ADA`/`2AD9` and the vendor notify characteristic `FFF1`,
  reads device info and the speed range.
  For pads exposing the `FFF0/FFF1/FFF2` vendor service (this ESLinker pad),
  belt control goes through the vendor protocol: handshake, unlock and
  500 ms speed/incline keepalive frames on `FFF2`. FTMS Control Point writes
  (with the optional Huawei `d18d2c10` name-suffix unlock) remain for FTMS
  pads that lack the vendor service.
- **FTMS** (`src/ftms.rs`): pure decoders/encoders with unit tests. The tested
  pad reports flags `0x0484` (speed, total distance, energy, elapsed time).
- **Discord** (`src/discord.rs`): local Discord IPC (`discord-ipc-0..9`,
  including Vesktop's arRPC socket), SET_ACTIVITY with
  `details = "2.0 mph"`, `state = "0.83 mi · 92 kcal"` and a session start
  timestamp for the elapsed timer. Clears the activity when the pad
  disconnects or stops sending telemetry for 15 s.
- **Plugins** (`src/plugins.rs`): archived for now. The host code remains but
  plugins are not loaded unless `--plugin-dir` is passed explicitly; the
  installed plugin directory was moved to
  `~/.config/walkingpad-dk38/plugins-archive-2026-12-27/`.
- **History** (`src/history.rs`): records completed walking sessions as JSON
  Lines while connected and publishes today's totals in shared state (shown in
  the GUI header and state snapshots).
- **Profiles** (`src/profiles.rs`): persistent profiles
  (`~/.config/walkingpad-dk38/profiles.json`) with weight/height/birth
  year/sex, daily time and distance goals, and notes. The active profile id is
  stamped on new sessions; the GUI edits body metrics in imperial units and
  shows BMI/age.
- **IPC** (`src/ipc.rs`): daemon-side Unix socket server streams JSON state
  snapshots and accepts control/config commands; the GUI-side client reconnects
  automatically and mirrors snapshots into the UI state.
- **GUI** (`src/ui.rs`): egui/eframe dark dashboard with **Dashboard**,
  **History** and **Profiles** tabs, live tiles, controls, device info, Discord
  status and an event log. History shows the in-progress session,
  completed sessions (date/time, duration, distance, avg/max speed, kcal,
  profile, activity, notes) with search/filter and an Edit dialog for activity
  and notes. Profiles shows today's goal progress, all-time totals and the
  profile editor. Controls send commands to the daemon over IPC; the first
  control command asks for confirmation because engaging the vendor link
  stops/resets the current belt session.

## Build and run

Requirements: Rust 1.85+, BlueZ (`bluetoothd` running), Linux Wayland/X11 for
the GUI. A Bluetooth adapter must be powered and the pad not connected to the
phone app (the pad takes one connection at a time).

```sh
cargo build --release

# GUI (auto-connects to ESLinker-*)
./target/release/walkingpad-dk38

# Headless: print metrics and publish Discord activity
./target/release/walkingpad-dk38 --headless

# Explicit device / own Discord application
./target/release/walkingpad-dk38 --addr 3B:B9:37:C5:B3:65 --client-id <APP_ID>

# Install the binary, app icon and desktop launcher for the current user
./contrib/install.sh
```

### CLI

| Flag | Default / env | Meaning |
| --- | --- | --- |
| `--headless` | off | No GUI; auto-connect, print metrics, publish Discord presence |
| `--addr <MAC>` | `WALKINGPAD_ADDR` | Exact Bluetooth address (disables name discovery) |
| `--device <prefix>` | `ESLinker` (`WALKINGPAD_DEVICE`) | Name prefix to discover |
| `--client-id <id>` | `DISCORD_CLIENT_ID` | Discord application ID for Rich Presence |
| `--no-discord` | off | Disable Discord activity |
| `--ipc-path <path>` | `DISCORD_IPC_PATH` / auto | Explicit Discord IPC socket |
| `--plugin-dir <path>` | none (archived) | Explicit plugin directory; required to re-enable plugins |
| `--no-plugins` | off | Disable plugins |
| `--no-auto-connect` | off | Wait for the GUI Connect button |
| `--control` | off in `--headless` | Allow belt control in headless mode (engages on first command) |
| `--no-control` | off | Force read-only mode (telemetry + Discord only) |
| `--view <view>` | `dashboard` | Initial GUI tab: `dashboard`, `history`, or `profiles` |
| `--command <cmd>` | `WALKINGPAD_COMMAND` | One-shot control (`start`, `pause`, `stop`, `speed=2.0` (mph), `speed=live`), then exit |

`--command speed=<mph>` takes the speed in mph (the pad's native display unit)
and converts it to km/h internally. `speed=live` sends the speed the belt is
already running at (a no-op target), useful for verifying control permission
safely.

**Control is opt-in for the long-running tracker.** The GUI starts with control
allowed but on standby: it uses read-only FTMS telemetry until the first button
press, then shows a confirmation dialog ("Engage belt control?") and connects
the vendor link only after confirming. Headless mode is read-only by default
(`--headless` = tracking + Discord activity only); pass `--control` to allow
external control clients to drive the belt.

### Tray, window icon and logo

- `assets/logo.png` — project logo (used in this README).
- `assets/icon.png` — 128×128 app/tray icon derived from the logo.
- The GUI window uses `assets/icon.png` as its window icon and registers a
  StatusNotifierItem tray icon on KDE/freedesktop desktops (`ksni`). Tray menu:
  Show window, Hide window, Start / Resume, Pause, Stop, Quit. Belt-control
  items only appear after control has been engaged in the window; before that
  the menu shows "Open window to engage belt control" (or "Read-only" in
  `--no-control`). The window close button exits the app (flushing history);
  **Hide window** hides it to the tray, **Show window** brings it back, and
  **Quit** also exits. If no tray host is available the app logs a warning and
  runs without a tray icon.
- `contrib/install.sh` installs the release binary to `~/.local/bin`, the icon
  to `~/.local/share/icons/hicolor/128x128/apps/walkingpad-dk38.png` and the
  launcher to `~/.local/share/applications/walkingpad-dk38.desktop`.

### Control protocol notes

The Besyfit app (`com.besy.fit`) classifies this pad under its YIJIAN mill
family (`ESLinker` name) rather than as a standard FTMS mill, and controls it
over the vendor service `0xFFF0`:

- `FFF1` (notify) carries the pad's frames; `FFF2` (write) takes commands.
- **Handshake**: write `08 01 01` to `FFF2`. The pad replies
  `08 04 01 00 00 01` on `FFF1`.
- **Unlock**: write `08 04 01 00 00 01`, then query speed limits with
  `09 01 01`. The tested pad replies `09 02 05 28` (raw 0.5–4.0, 0.1 mph
  units). The vendor range overrides the FTMS speed range for control/GUI
  bounds, so the speed slider and target commands expose **0.5–4.0 mph**;
  the default target is **2.0 mph**.
- **Drive**: every 500 ms while engaged, write speed `01 01 <raw>` and
  incline `04 01 00`. `raw = round(kmh × 0.62137 × 10)` - e.g. 3.2 km/h sends
  `raw = 20` (2.0 mph). The pad travels in 0.1 mph steps with 1 mph = 1.6 km/h.
- **Stop / pause**: send speed `01 01 00` (and incline 0). A non-zero target
  starts the belt after its short start-up countdown; speed 0 stops it.
- Telemetry frames include `E0 ...` (speed) and `E1 ...` (incline). In normal
  read-only mode live distance, elapsed time and energy come from FTMS
  Treadmill Data (`2ACD`). After vendor control is engaged FTMS data stops; the
  app then takes speed from `E0` frames and integrates distance, elapsed time
  and an estimated energy value locally from that speed.

- **Important:** the vendor handshake puts the pad into app-control mode. On the
  tested unit FTMS telemetry stops and the belt stops / drops to its minimum
  speed until a speed target arrives. The GUI therefore asks for confirmation
  before engaging the vendor link on the first control action (and only shows
  tray control items once engaged), and the default headless tracker is
  read-only (`--no-control` / no `--control`), so normal tracking and Discord
  activity never disturb a walking session. Once the vendor link is engaged,
  live speed keeps updating from the `0xE0` vendor frames and distance, elapsed
  time and energy are integrated locally from that speed.

The pad's FTMS Control Point (`2AD9`) answered `0x05` (control not permitted)
to `REQUEST_CONTROL` and `SET_TARGET_SPEED` on the tested unit, including
after the `d18d2c10` Huawei-style unlock frame
`[0x01, 0x00, d0..d5]` (name suffix `C5B365` → `0C 05 0B 03 06 05`). That path
is therefore not used for ESLinker pads here, though the code remains for
other FTMS treadmills.

### Discord activity

The publisher talks to the local Discord IPC socket. On this desktop Vesktop
(arRPC) provides `/run/user/<uid>/discord-ipc-0` when *Settings → Rich Presence
(arRPC)* is enabled; official Discord desktop also works. No bot token is
required - just a Discord application ID for the activity name.

The fallback ID (`1427646997648773230`) is actually the **Feishin/Soundboard**
Discord application (from the existing NaviComCord bot token), so it displays
as "Feishin".

**Coexisting with Feishin and detected games:** Discord's desktop client
publishes at most one local RPC activity without the Listening type (the first
connected non-listening client wins, so Feishin's `Playing` activity occupies
that slot), plus at most one **Listening** activity (type `2`). Native game
detection is a separate activity. WalkingPad therefore publishes its presence
as a Listening activity: the card shows **Listening to WalkingPad DK-38** with
speed and distance/kcal while Feishin and a detected game still show as
`Playing`. Verified live through the Discord Gateway presence list containing
WalkingPad (type 2), a detected game (type 0), and Feishin (type 0)
simultaneously. The publisher re-sends every 6 s (within Discord's
5-updates-per-20-s limit) to stay current and refresh after Feishin's 15 s
updates.

To get a proper **WalkingPad** application name and icon, create a free Discord
application in the [Discord Developer Portal](https://discord.com/developers/applications?new_application=true)
(no bot or token needed; just copy the **Application ID**), then save it:

```sh
mkdir -p ~/.config/walkingpad-dk38
printf '%s\n' '<YOUR_APPLICATION_ID>' > ~/.config/walkingpad-dk38/discord-client-id
```

That file is read by both the GUI and headless service. You can also pass
`--client-id <id>` or set `DISCORD_CLIENT_ID` (those override the file). When
using a dedicated app, details show `2.0 mph`; with the fallback Feishin app ID
the details line is prefixed `WalkingPad ·` so it is distinguishable.

While live the activity shows (as a Listening activity so it coexists with
Feishin/games):

- with a dedicated app: details `2.0 mph`, state `0.83 mi · 92 kcal`
- with the fallback Feishin app: details `WalkingPad · 2.0 mph`, state `0.83 mi · 92 kcal`
- elapsed timer from the pad's `elapsed_s`

### Plugins (archived)

Plugins are removed from normal operation for now and archived:

- installed config: `~/.config/walkingpad-dk38/plugins-archive-2026-12-27/`
  (contains the former `http-bridge` plugin);
- repository: `archive/plugins/` (protocol doc and HTTP bridge example);
- runtime: no plugin is loaded unless `--plugin-dir <path>` is passed
  explicitly; the GUI no longer shows a Plugins card.

The archived `http-bridge` previously served `/activity` and `/sessions` on
port 8787, including for the Android Health Connect companion. With plugins
archived, that bridge and the Health Connect sync are paused. To re-enable it
temporarily, pass `--plugin-dir archive/plugins` (or the archived installed
directory) and see [archive/plugins/PLUGINS.md](archive/plugins/PLUGINS.md).

### Samsung Health integration (paused while bridge plugin is archived)

Samsung Health synchronises with Android **Health Connect** in both directions
since version 6.22.5: apps can write Health Connect records and Samsung Health
retrieves them ([Samsung Developer](https://developer.samsung.com/health/blog/en/accessing-samsung-health-data-through-health-connect),
[Health Connect workouts](https://developer.android.com/health-and-fitness/health-connect/experiences/workouts)).

`android/health-connect-sync/` is a small companion app that polls
`GET /sessions` from the desktop bridge and writes, for each completed session:

- `ExerciseSessionRecord` (walking, start/end, title/notes)
- `DistanceRecord`
- `TotalCaloriesBurnedRecord`

Records use deterministic `clientRecordId`s (`wp-ex-<id>`, `wp-dist-<id>`,
`wp-cal-<id>`) and a fresh `clientRecordVersion` per sync so `insertRecords`
upserts instead of duplicating (Health Connect only overwrites when the version
is higher). Metadata uses `activelyRecorded` with
`Device(TYPE_UNKNOWN, "Lichico", "DK-38AB-2")` (the stable 1.1.0 client has no
`TYPE_FITNESS_MACHINE` constant). The app supports manual sync and an optional
15-minute `WorkManager` auto-sync (network required, writes only — no Health
Connect background-read permission).

Phone setup: enable **Samsung Health → Settings → Health Connect** (Get started,
allow data sharing) and **Settings → Health Connect → App permissions → Samsung
Health** (exercise/distance/calories), turn on **Settings → Sync with Samsung
Cloud**, install the companion app, enter `http://192.168.1.29:8787` and the
token from `~/.config/walkingpad-dk38/bridge-token`, grant Health Connect write
permissions, and tap **Sync**. Open Samsung Health home and pull to refresh to
retrieve the new Health Connect records. See
[`android/health-connect-sync/README.md`](android/health-connect-sync/README.md)
for build/setup details and the Health Connect research notes (upsert rules,
metadata, Samsung sync timing, Wear OS limitation). The Android APK is built by
GitHub Actions CI (`walkingpad-health-sync-debug` artifact); the desktop
`/sessions` endpoint it consumes is tested.

## systemd user unit (headless)

`contrib/walkingpad-dk38.service`:

```sh
mkdir -p ~/.config/systemd/user
cp contrib/walkingpad-dk38.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now walkingpad-dk38
```

Only one BLE connection is possible at a time. The daemon holds an exclusive
owner lock (`$XDG_RUNTIME_DIR/walkingpad-dk38.lock`) and serves the GUI over
`$XDG_RUNTIME_DIR/walkingpad-dk38.sock`. Open the GUI whenever you like; it
attaches to the running daemon and closing it leaves tracking, Discord and
history untouched. Start the service with `systemctl --user start
walkingpad-dk38` once; the GUI can also start it automatically. The unit passes
`--control` so client commands can use lazy vendor control (no handshake until
the first Start/Pause/Stop/Set speed command). `--command` one-shots still
respect the owner lock and will refuse while the daemon owns the pad.

## Project layout

```
src/ftms.rs     FTMS decode/encode + vendor metric integration + tests
src/ble.rs      scan/connect/subscribe/control
src/state.rs    shared PadState
src/history.rs  JSONL session history + today totals + tests
src/profiles.rs persistent profiles (body metrics, goals) + tests
src/units.rs    imperial display conversions (mph, miles) + tests
src/discord.rs  Discord IPC Rich Presence
src/plugins.rs  archived plugin host + tests
src/ui.rs       egui GUI
src/tray.rs     StatusNotifierItem system tray
src/main.rs     CLI, tasks, headless/one-shot modes
contrib/        systemd unit, desktop entry, install script
archive/plugins/ archived plugin protocol + http-bridge example (disabled)
android/health-connect-sync/   Health Connect → Samsung Health companion
.github/workflows/ci.yml      clippy + tests + release build
```

### Session history

Completed sessions are appended to
`~/.local/share/walkingpad-dk38/sessions.jsonl` (one JSON object per line):

```json
{"id":"wp-1766660000000","profile_id":"default","activity":"walking","started_at":"2026-12-25T12:02:28+01:00","ended_at":"2026-12-25T12:17:00+01:00","elapsed_s":872,"distance_m":775,"energy_kcal":50,"avg_speed_kmh":3.2,"max_speed_kmh":3.2,"notes":"felt good","tags":[]}
```

Sessions use the pad's cumulative FTMS counters (`elapsed_s`, distance, energy),
so joining a walk mid-session still records the full belt session. The active
session is persisted atomically to `active.json` every 5 s and on shutdown;
after a tracker restart it resumes the same session without losing or
duplicating distance. A session is appended once to `sessions.jsonl` when the
pad resets its counters (including when the vendor handshake resets the pad) or
the BLE link stays disconnected for about 5 s. A persisted session finalized on
a later day keeps its last observation time for day attribution. Today's totals
(completed + active) are exposed in the GUI header and in state snapshots as
`today_distance_m` / `today_elapsed_s`. Energy in vendor-control
mode is an estimate (`0.018 × km/h × seconds`).
The GUI, tray, Discord activity, headless log and control messages display
imperial units (mph, miles, min/mi); the JSONL file keeps canonical SI fields.
Each session carries its profile id, activity type and notes; the GUI History
tab edits activity/notes in place.

## License

MIT. See [LICENSE](LICENSE).
