//! Discord Rich Presence over the local Discord IPC protocol.
//!
//! Works with the official Discord desktop client as well as Vesktop's arRPC
//! bridge (which listens on `$XDG_RUNTIME_DIR/discord-ipc-0`). The publisher
//! runs on its own thread, polls the shared `PadState`, and sends SET_ACTIVITY
//! whenever the published content changes.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Discord's desktop client publishes at most one non-listening local RPC
/// activity plus one Listening activity. Feishin already occupies the
/// non-listening slot while music plays (and native game detection can also be
/// present), so WalkingPad uses the Listening slot (type 2) to be visible
/// alongside them instead of being dropped. Keep re-sending every 6 s (within
/// Discord's 5-per-20 s limit) because Feishin refreshes its activity too.
const ACTIVITY_KEEPALIVE: Duration = Duration::from_secs(6);
const ACTIVITY_TYPE_LISTENING: u32 = 2;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use crate::state::{DiscordState, PadState, SharedState};
use crate::units;

const DISPLAY_NAME: &str = "WalkingPad DK-38";

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const OP_PING: u32 = 3;
const OP_PONG: u32 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ActivityKey {
    details: String,
    state: String,
    start_sec: Option<u64>,
}

#[derive(Debug, Clone)]
struct DesiredActivity {
    key: ActivityKey,
    json: Value,
    display: String,
}

pub fn spawn_thread(state: SharedState) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("discord-presence".to_string())
        .spawn(move || run(state))
        .expect("spawn discord presence thread")
}

fn run(state: SharedState) {
    let mut socket: Option<DiscordSocket> = None;
    let mut last_key: Option<Option<ActivityKey>> = None;
    let mut last_sent = Instant::now() - ACTIVITY_KEEPALIVE;
    let mut stable_start: Option<u64> = None;
    let mut last_elapsed: Option<u16> = None;
    let mut nonce: u64 = 0;

    loop {
        let snap = { state.lock().unwrap().clone() };
        let client_id = snap.discord.client_id.trim().to_string();
        let enabled = snap.discord.enabled && !client_id.is_empty();

        if !enabled {
            if let Some(mut s) = socket.take() {
                let _ = s.set_activity(None, &mut nonce);
            }
            update_discord(&state, |d| {
                d.connected = false;
                d.last_error = None;
                d.last_activity = None;
            });
            last_key = None;
            stable_start = None;
            last_elapsed = None;
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }

        if socket.as_ref().is_some_and(|s| s.client_id != client_id) {
            if let Some(mut s) = socket.take() {
                let _ = s.set_activity(None, &mut nonce);
            }
            last_key = None;
        }

        if socket.is_none() {
            match DiscordSocket::connect(snap.discord.ipc_path.as_deref(), &client_id) {
                Ok(s) => {
                    socket = Some(s);
                    last_key = None;
                    update_discord(&state, |d| {
                        d.connected = true;
                        d.last_error = None;
                    });
                }
                Err(e) => {
                    update_discord(&state, |d| {
                        d.connected = false;
                        d.last_error = Some(format!("{e:#}"));
                    });
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                }
            }
        }

        if !snap.is_live() {
            stable_start = None;
            last_elapsed = None;
        } else {
            let elapsed = snap.data.elapsed_s;
            if let (Some(prev), Some(cur)) = (last_elapsed, elapsed) {
                if cur.saturating_add(2) < prev {
                    stable_start = None;
                }
            }
            if stable_start.is_none() {
                let now_sec = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                stable_start = Some(now_sec.saturating_sub(elapsed.unwrap_or(0) as u64));
            }
            last_elapsed = elapsed;
        }
        let desired = build_activity(&snap, stable_start);
        let key = desired.as_ref().map(|d| d.key.clone());
        let changed = last_key.as_ref() != Some(&key);
        let keepalive = desired.is_some() && last_sent.elapsed() >= ACTIVITY_KEEPALIVE;
        if changed || keepalive {
            let s = socket.as_mut().unwrap();
            match s.set_activity(desired.as_ref(), &mut nonce) {
                Ok(()) => {
                    last_key = Some(key);
                    last_sent = Instant::now();
                    let text = desired.as_ref().map(|d| d.display.clone());
                    update_discord(&state, |d| {
                        d.connected = true;
                        d.last_error = None;
                        d.last_activity = text;
                    });
                }
                Err(e) => {
                    update_discord(&state, |d| {
                        d.last_error = Some(format!("{e:#}"));
                    });
                    socket = None;
                    last_key = None;
                }
            }
        }

        if let Some(s) = socket.as_mut() {
            if let Err(e) = s.pump() {
                update_discord(&state, |d| {
                    d.last_error = Some(format!("{e:#}"));
                    d.connected = false;
                });
                socket = None;
                last_key = None;
            }
        }

        std::thread::sleep(Duration::from_millis(400));
    }
}

fn update_discord(state: &SharedState, f: impl FnOnce(&mut DiscordState)) {
    let mut st = state.lock().unwrap();
    f(&mut st.discord);
}

/// Build the activity for the current pad state, or `None` when the pad is not live.
fn build_activity(snap: &PadState, session_start: Option<u64>) -> Option<DesiredActivity> {
    if !snap.is_live() {
        return None;
    }

    let speed_mph = units::kmh_to_mph(snap.data.speed_kmh());
    let distance_mi =
        units::meters_to_miles(snap.data.total_distance_m.unwrap_or(0) as f64);

    // The fallback application ID belongs to the Feishin/Soundboard application;
    // label the line so the walking activity is unambiguous until a dedicated
    // WalkingPad Discord application ID is configured.
    let details = if snap.discord.client_id == crate::DEFAULT_DISCORD_CLIENT_ID {
        format!("WalkingPad · {speed_mph:.1} mph")
    } else {
        format!("{speed_mph:.1} mph")
    };
    let mut state_parts = vec![format!("{distance_mi:.2} mi")];
    if let Some(kcal) = snap.data.total_energy_kcal {
        if kcal > 0 {
            state_parts.push(format!("{kcal} kcal"));
        }
    }
    let state_line = state_parts.join(" · ");

    let start_sec = session_start;

    let key = ActivityKey {
        details: details.clone(),
        state: state_line.clone(),
        start_sec,
    };

    let mut activity = json!({
        "type": ACTIVITY_TYPE_LISTENING,
        "name": DISPLAY_NAME,
        "details": details,
        "state": state_line,
        "instance": false,
    });
    if let Some(start) = start_sec {
        activity["timestamps"] = json!({ "start": start * 1000 });
    }

    let display = format!("{details} · {state_line}");
    Some(DesiredActivity {
        key,
        json: activity,
        display,
    })
}

struct DiscordSocket {
    stream: UnixStream,
    client_id: String,
    buf: Vec<u8>,
}

impl DiscordSocket {
    fn connect(explicit_path: Option<&str>, client_id: &str) -> Result<Self> {
        let path = resolve_path(explicit_path)?;
        let stream = UnixStream::connect(&path)
            .with_context(|| format!("connecting to Discord IPC at {}", path.display()))?;
        stream.set_read_timeout(Some(Duration::from_millis(120)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;

        let mut s = Self {
            stream,
            client_id: client_id.to_string(),
            buf: Vec::new(),
        };
        s.write_frame(OP_HANDSHAKE, &json!({ "v": 1, "client_id": client_id }))?;

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            match s.read_frame()? {
                Some((OP_CLOSE, val)) => bail!("Discord closed the connection: {val}"),
                Some((OP_PING, val)) => s.write_frame(OP_PONG, &val)?,
                Some((OP_FRAME, val)) => {
                    if val.get("cmd").and_then(Value::as_str) == Some("DISPATCH") {
                        return Ok(s);
                    }
                }
                Some(_) => {}
                None => std::thread::sleep(Duration::from_millis(15)),
            }
        }
        bail!("timed out waiting for the Discord handshake")
    }

    fn write_frame(&mut self, op: u32, value: &Value) -> Result<()> {
        let payload = serde_json::to_vec(value)?;
        self.stream.write_all(&op.to_le_bytes())?;
        self.stream.write_all(&(payload.len() as u32).to_le_bytes())?;
        self.stream.write_all(&payload)?;
        self.stream.flush()?;
        Ok(())
    }

    /// Read one frame; `Ok(None)` when no complete frame is buffered yet.
    fn read_frame(&mut self) -> Result<Option<(u32, Value)>> {
        if let Some(frame) = self.take_frame() {
            return Ok(Some(frame));
        }
        let mut tmp = [0u8; 4096];
        match self.stream.read(&mut tmp) {
            Ok(0) => bail!("Discord IPC connection closed"),
            Ok(n) => self.buf.extend_from_slice(&tmp[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) =>
            {
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        }
        Ok(self.take_frame())
    }

    fn take_frame(&mut self) -> Option<(u32, Value)> {
        if self.buf.len() < 8 {
            return None;
        }
        let op = u32::from_le_bytes(self.buf[0..4].try_into().unwrap());
        let len = u32::from_le_bytes(self.buf[4..8].try_into().unwrap()) as usize;
        if len > 1024 * 1024 || self.buf.len() < 8 + len {
            return None;
        }
        let payload = self.buf[8..8 + len].to_vec();
        self.buf.drain(..8 + len);
        let value = serde_json::from_slice(&payload).unwrap_or(Value::Null);
        Some((op, value))
    }

    /// Send SET_ACTIVITY (or clear it when `desired` is `None`).
    fn set_activity(&mut self, desired: Option<&DesiredActivity>, nonce: &mut u64) -> Result<()> {
        *nonce += 1;
        let mut args = serde_json::Map::new();
        args.insert("pid".into(), json!(std::process::id()));
        if let Some(d) = desired {
            args.insert("activity".into(), d.json.clone());
        }
        let frame = json!({
            "cmd": "SET_ACTIVITY",
            "args": Value::Object(args),
            "nonce": format!("walkingpad-{nonce}"),
        });
        self.write_frame(OP_FRAME, &frame)?;

        // Read the response briefly so rejections surface instead of failing silently.
        let deadline = Instant::now() + Duration::from_millis(350);
        while Instant::now() < deadline {
            match self.read_frame()? {
                Some((OP_FRAME, val)) => {
                    if val.get("evt").and_then(Value::as_str) == Some("ERROR") {
                        bail!(
                            "Discord rejected the activity: {}",
                            val.get("data").cloned().unwrap_or(Value::Null)
                        );
                    }
                    if val.get("cmd").and_then(Value::as_str) == Some("SET_ACTIVITY") {
                        return Ok(());
                    }
                }
                Some((OP_PING, val)) => self.write_frame(OP_PONG, &val)?,
                Some((OP_CLOSE, val)) => bail!("Discord closed the connection: {val}"),
                Some(_) => {}
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        Ok(())
    }

    /// Drain incoming frames while idle; answer pings and detect disconnects.
    fn pump(&mut self) -> Result<()> {
        loop {
            match self.read_frame()? {
                Some((OP_PING, val)) => self.write_frame(OP_PONG, &val)?,
                Some((OP_CLOSE, val)) => bail!("Discord closed the connection: {val}"),
                Some((OP_FRAME, val)) => {
                    if val.get("evt").and_then(Value::as_str) == Some("ERROR") {
                        let data = val.get("data").cloned().unwrap_or(serde_json::Value::Null);
                        tracing::warn!("Discord RPC error: {data}");
                    }
                }
                Some(_) => {}
                None => return Ok(()),
            }
        }
    }
}

fn resolve_path(explicit_path: Option<&str>) -> Result<PathBuf> {
    if let Some(raw) = explicit_path {
        let p = PathBuf::from(raw);
        if p.exists() {
            return Ok(p);
        }
        bail!("Discord IPC socket not found at {raw}");
    }

    let mut dirs: Vec<PathBuf> = Vec::new();
    for var in ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"] {
        if let Ok(v) = std::env::var(var) {
            if !v.is_empty() {
                dirs.push(PathBuf::from(v));
            }
        }
    }
    dirs.push(PathBuf::from("/tmp"));

    let mut candidates: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        for i in 0..10 {
            candidates.push(dir.join(format!("discord-ipc-{i}")));
        }
        for sub in [
            "app/com.discordapp.Discord",
            "app/com.discordapp.DiscordCanary",
            "snap.discord",
        ] {
            for i in 0..10 {
                candidates.push(dir.join(sub).join(format!("discord-ipc-{i}")));
            }
        }
    }
    candidates
        .into_iter()
        .find(|p| p.exists())
        .ok_or_else(|| anyhow!("no Discord IPC socket found (is Discord/Vesktop running?)"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ConnectionState;
    use std::time::Instant;

    #[test]
    fn walking_activity_uses_listening_type_to_coexist_with_playing_rpc() {
        let mut st = PadState {
            connection: ConnectionState::Connected,
            last_notification: Some(Instant::now()),
            ..Default::default()
        };
        st.discord.client_id = "1586705324474376408".to_string();
        st.data.speed_kmh = Some(3.218);
        st.data.total_distance_m = Some(1931);
        st.data.elapsed_s = Some(1800);
        st.data.total_energy_kcal = Some(114);

        let activity = build_activity(&st, Some(1_000)).expect("live activity");
        assert_eq!(activity.json["type"], ACTIVITY_TYPE_LISTENING);
        assert_eq!(activity.json["details"], "2.0 mph");
        assert_eq!(activity.json["state"], "1.20 mi · 114 kcal");
        assert_eq!(activity.json["timestamps"]["start"], 1_000_000);
    }
}
