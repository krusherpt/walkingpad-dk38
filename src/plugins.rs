//! External plugin host.
//!
//! A plugin is any executable described by a `plugin.json` manifest:
//!
//! ```json
//! { "name": "http-bridge", "description": "Serves pad state over HTTP",
//!   "command": ["python3", "http_bridge.py", "--port", "8787"] }
//! ```
//!
//! Protocol: newline-delimited JSON over stdin/stdout.
//! - Host → plugin: `hello`, `state`, `goodbye` (see `build_state_message`).
//! - Plugin → host: `{"cmd":"start"}`, `{"cmd":"pause"}`, `{"cmd":"stop"}`,
//!   `{"cmd":"set_speed","kmh":3.0}`, `{"cmd":"log","message":"..."}`.
//!
//! Plugin stderr is inherited from the host for easy debugging.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedSender;

use crate::ble::BleCommand;
use crate::ftms::ControlCommand;
use crate::state::{self, ConnectionState, PadState, PluginStatus, SharedState};
use crate::units;

const PROTOCOL_VERSION: u32 = 1;
const HEARTBEAT: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_millis(250);
const MAX_RESTARTS: u32 = 10;

#[derive(Debug, Clone, Deserialize)]
pub struct PluginManifest {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub command: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

fn default_true() -> bool {
    true
}

/// Find plugin manifests in `dir`.
///
/// Each plugin is either `<dir>/<name>/plugin.json` or a flat `<dir>/<name>.json`.
/// Disabled manifests are skipped. Returns `(plugin_dir, manifest)` pairs and
/// human-readable warnings for manifests that failed to parse.
pub fn discover(dir: &Path) -> (Vec<(PathBuf, PluginManifest)>, Vec<String>) {
    let mut found = Vec::new();
    let mut warnings = Vec::new();

    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (found, warnings),
        Err(e) => {
            warnings.push(format!("cannot read {}: {e}", dir.display()));
            return (found, warnings);
        }
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let manifest_path = if path.is_dir() {
            path.join("plugin.json")
        } else if path.extension().and_then(|s| s.to_str()) == Some("json") {
            path.clone()
        } else {
            continue;
        };
        if !manifest_path.is_file() {
            continue;
        }
        match load_manifest(&manifest_path) {
            Ok(manifest) => {
                if manifest.enabled {
                    let base = manifest_path.parent().unwrap_or(dir).to_path_buf();
                    found.push((base, manifest));
                }
            }
            Err(e) => warnings.push(format!("{}: {e:#}", manifest_path.display())),
        }
    }

    found.sort_by(|a, b| a.1.name.cmp(&b.1.name));
    (found, warnings)
}

fn load_manifest(path: &Path) -> Result<PluginManifest> {
    let raw = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let manifest: PluginManifest = serde_json::from_str(&raw).context("parsing plugin.json")?;
    if manifest.name.trim().is_empty() {
        return Err(anyhow!("manifest name is empty"));
    }
    if manifest.command.is_empty() || manifest.command[0].trim().is_empty() {
        return Err(anyhow!("manifest command is empty"));
    }
    Ok(manifest)
}

struct PluginProc {
    manifest: PluginManifest,
    dir: PathBuf,
    child: Child,
    stdin: Arc<Mutex<ChildStdin>>,
    running: bool,
    restarts: u32,
    last_start: Instant,
    last_error: Option<String>,
    last_message: Option<String>,
    hello_sent: bool,
}

impl PluginProc {
    fn spawn(
        dir: PathBuf,
        manifest: PluginManifest,
        line_tx: &Sender<(String, String)>,
        restarts: u32,
    ) -> Result<Self> {
        let mut command = Command::new(&manifest.command[0]);
        command
            .args(&manifest.command[1..])
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .envs(&manifest.env);
        let mut child = command
            .spawn()
            .with_context(|| format!("spawning `{}`", manifest.command.join(" ")))?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow!("no stdin pipe"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow!("no stdout pipe"))?;
        spawn_reader(manifest.name.clone(), stdout, line_tx.clone());
        Ok(Self {
            manifest,
            dir,
            child,
            stdin: Arc::new(Mutex::new(stdin)),
            running: true,
            restarts,
            last_start: Instant::now(),
            last_error: None,
            last_message: None,
            hello_sent: false,
        })
    }

    fn mark_dead(&mut self, reason: String) {
        if self.running {
            self.running = false;
            self.last_error = Some(reason);
        }
    }
}

fn spawn_reader(name: String, stdout: ChildStdout, tx: Sender<(String, String)>) {
    let _ = thread::Builder::new()
        .name(format!("plugin-out-{name}"))
        .spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(line) => {
                        let line = line.trim().to_string();
                        if !line.is_empty() && tx.send((name.clone(), line)).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
}

/// Handle for shutting the plugin manager down cleanly.
pub struct PluginHost {
    shutdown: Arc<AtomicBool>,
    pids: Arc<Mutex<Vec<u32>>>,
    join: Option<thread::JoinHandle<()>>,
}

impl PluginHost {
    pub fn start(state: SharedState, ble_tx: UnboundedSender<BleCommand>, dir: PathBuf) -> Self {
        let shutdown = Arc::new(AtomicBool::new(false));
        let pids = Arc::new(Mutex::new(Vec::new()));
        let join = {
            let state = state.clone();
            let shutdown = shutdown.clone();
            let pids = pids.clone();
            thread::Builder::new()
                .name("plugins".to_string())
                .spawn(move || manager(state, ble_tx, dir, shutdown, pids))
                .ok()
        };
        Self {
            shutdown,
            pids,
            join,
        }
    }

    /// Signal the manager to send `goodbye`, kill managed children and exit.
    pub fn stop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        // Fallback in case a child ignored pipe closure / manager panicked.
        let pids = self.pids.lock().unwrap().clone();
        for pid in pids {
            let _ = Command::new("kill")
                .arg(pid.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

fn manager(
    state: SharedState,
    ble_tx: UnboundedSender<BleCommand>,
    dir: PathBuf,
    shutdown: Arc<AtomicBool>,
    pids: Arc<Mutex<Vec<u32>>>,
) {
    let (line_tx, line_rx) = mpsc::channel::<(String, String)>();
    let (found, warnings) = discover(&dir);
    for warning in warnings {
        state::push_event(&state, format!("Plugin: {warning}"));
    }
    if found.is_empty() && dir.exists() {
        state::push_event(
            &state,
            format!("No enabled plugins found in {}", dir.display()),
        );
    }

    let mut procs: Vec<PluginProc> = Vec::new();
    for (base, manifest) in found {
        let name = manifest.name.clone();
        match PluginProc::spawn(base, manifest, &line_tx, 0) {
            Ok(proc) => {
                pids.lock().unwrap().push(proc.child.id());
                state::push_event(&state, format!("Plugin started: {name}"));
                procs.push(proc);
            }
            Err(e) => {
                state::push_event(&state, format!("Plugin `{name}` failed to start: {e:#}"));
            }
        }
    }

    let mut last_key = String::new();
    let mut last_heartbeat = Instant::now() - HEARTBEAT;

    while !shutdown.load(Ordering::SeqCst) {
        // Commands and log lines from plugins.
        while let Ok((name, line)) = line_rx.try_recv() {
            if let Some(p) = procs.iter_mut().find(|p| p.manifest.name == name) {
                handle_plugin_line(&state, &ble_tx, p, &line);
            }
        }

        // Process health + restarts.
        for p in procs.iter_mut() {
            if p.running {
                match p.child.try_wait() {
                    Ok(Some(status)) => {
                        p.mark_dead(format!("exited ({status})"));
                        state::push_event(
                            &state,
                            format!("Plugin `{}` exited ({status})", p.manifest.name),
                        );
                    }
                    Ok(None) => {}
                    Err(e) => p.mark_dead(format!("wait failed: {e}")),
                }
            } else if p.restarts < MAX_RESTARTS && !shutdown.load(Ordering::SeqCst) {
                let delay = match p.restarts {
                    0 => Duration::from_secs(2),
                    1 => Duration::from_secs(5),
                    _ => Duration::from_secs(15),
                };
                if p.last_start.elapsed() >= delay {
                    let next_restarts = p.restarts + 1;
                    match PluginProc::spawn(p.dir.clone(), p.manifest.clone(), &line_tx, next_restarts)
                    {
                        Ok(new_proc) => {
                            pids.lock().unwrap().push(new_proc.child.id());
                            state::push_event(
                                &state,
                                format!("Plugin restarted: {} (attempt {next_restarts})", new_proc.manifest.name),
                            );
                            *p = new_proc;
                        }
                        Err(e) => {
                            p.last_start = Instant::now();
                            p.restarts = next_restarts;
                            p.last_error = Some(format!("restart failed: {e:#}"));
                            state::push_event(
                                &state,
                                format!("Plugin `{}` restart failed: {e:#}", p.manifest.name),
                            );
                        }
                    }
                }
            }
        }

        // Broadcast state snapshots (on change, plus a heartbeat).
        let snapshot = state.lock().unwrap().clone();
        let (key, payload) = build_state_message(&snapshot);
        let send_state = key != last_key || last_heartbeat.elapsed() >= HEARTBEAT;
        if send_state {
            for p in procs.iter_mut() {
                if !p.running {
                    continue;
                }
                let hello = if p.hello_sent {
                    None
                } else {
                    Some(
                        json!({
                            "type": "hello",
                            "protocol": PROTOCOL_VERSION,
                            "app": "walkingpad-dk38",
                            "version": env!("CARGO_PKG_VERSION"),
                            "plugin": p.manifest.name,
                        })
                        .to_string(),
                    )
                };
                let write_result = {
                    let mut stdin = p.stdin.lock().unwrap();
                    (|| -> std::io::Result<()> {
                        if let Some(h) = &hello {
                            writeln!(stdin, "{h}")?;
                            stdin.flush()?;
                        }
                        writeln!(stdin, "{payload}")?;
                        stdin.flush()
                    })()
                };
                match write_result {
                    Ok(()) => {
                        if hello.is_some() {
                            p.hello_sent = true;
                        }
                    }
                    Err(_) => {
                        let name = p.manifest.name.clone();
                        p.mark_dead("stdin closed".to_string());
                        state::push_event(&state, format!("Plugin `{name}` stdin closed"));
                    }
                }
            }
            last_key = key;
            last_heartbeat = Instant::now();
        }

        publish_status(&state, &procs);
        thread::sleep(TICK);
    }

    // Shutdown: say goodbye and make sure no child outlives the host.
    for p in procs.iter_mut() {
        if p.running {
            if let Ok(mut stdin) = p.stdin.lock() {
                let _ = writeln!(stdin, "{}", json!({"type": "goodbye"}));
                let _ = stdin.flush();
            }
            let _ = p.child.kill();
            let _ = p.child.wait();
        }
    }
    pids.lock().unwrap().clear();
}

fn publish_status(state: &SharedState, procs: &[PluginProc]) {
    let list: Vec<PluginStatus> = procs
        .iter()
        .map(|p| PluginStatus {
            name: p.manifest.name.clone(),
            description: p.manifest.description.clone(),
            running: p.running,
            last_message: p.last_message.clone(),
            last_error: p.last_error.clone(),
        })
        .collect();
    let mut st = state.lock().unwrap();
    if st.plugins != list {
        st.plugins = list;
    }
}

fn build_state_message(snap: &PadState) -> (String, String) {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let connected = snap.connection == ConnectionState::Connected;
    let control_ready = connected && snap.control_allowed;
    let speed = (snap.data.speed_kmh() * 10.0).round() / 10.0;
    let distance_m = snap.data.total_distance_m;
    let distance_km = distance_m
        .map(|m| (m as f64 / 1000.0 * 1000.0).round() / 1000.0);
    let elapsed_s = snap.data.elapsed_s;
    let energy_kcal = snap.data.total_energy_kcal;
    let today_distance_m = snap.today_distance_m;
    let today_elapsed_s = snap.today_elapsed_s;
    let profile_id = snap.active_profile_id.clone();
    let target = (snap.target_speed * 10.0).round() / 10.0;
    let speed_range = snap
        .speed_range
        .as_ref()
        .map(|r| [r.min_kmh, r.max_kmh]);
    let round1 = |v: f64| (v * 10.0).round() / 10.0;
    let round2 = |v: f64| (v * 100.0).round() / 100.0;
    let speed_mph = round1(units::kmh_to_mph(snap.data.speed_kmh()));
    let distance_mi = distance_m.map(|m| round2(units::meters_to_miles(m as f64)));
    let today_distance_mi = round2(units::meters_to_miles(snap.today_distance_m as f64));
    let target_mph = round1(units::kmh_to_mph(snap.target_speed));
    let speed_range_mph = snap
        .speed_range
        .as_ref()
        .map(|r| [round1(units::kmh_to_mph(r.min_kmh)), round1(units::kmh_to_mph(r.max_kmh))]);

    let key = format!(
        "{connected}|{control_ready}|{profile_id}|{speed:.1}|{distance_m:?}|{elapsed_s:?}|{energy_kcal:?}|{today_distance_m}|{today_elapsed_s}|{target:.1}|{speed_range:?}"
    );

    let state_name = match snap.connection {
        ConnectionState::Disconnected => "disconnected",
        ConnectionState::Scanning => "scanning",
        ConnectionState::Connecting => "connecting",
        ConnectionState::Connected => "connected",
        ConnectionState::Reconnecting => "reconnecting",
    };

    let message = json!({
        "type": "state",
        "connected": connected,
        "connection": state_name,
        "control_ready": control_ready,
        "speed_kmh": speed,
        "distance_m": distance_m,
        "distance_km": distance_km,
        "elapsed_s": elapsed_s,
        "energy_kcal": energy_kcal,
        "today_distance_m": today_distance_m,
        "today_elapsed_s": today_elapsed_s,
        "profile_id": profile_id,
        "target_speed_kmh": target,
        "speed_range_kmh": speed_range,
        "speed_mph": speed_mph,
        "distance_mi": distance_mi,
        "today_distance_mi": today_distance_mi,
        "target_speed_mph": target_mph,
        "speed_range_mph": speed_range_mph,
        "timestamp_ms": now_ms,
    });

    (key, message.to_string())
}

fn handle_plugin_line(
    state: &SharedState,
    ble_tx: &UnboundedSender<BleCommand>,
    plugin: &mut PluginProc,
    line: &str,
) {
    let name = plugin.manifest.name.clone();
    let value: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => {
            let msg = format!("invalid JSON: {e}");
            plugin.last_error = Some(msg.clone());
            state::push_event(state, format!("Plugin `{name}`: {msg}"));
            return;
        }
    };

    let cmd = value.get("cmd").and_then(Value::as_str).unwrap_or("");
    match cmd {
        "set_speed" | "set_target_speed" => match value.get("kmh").and_then(Value::as_f64) {
            Some(kmh) => {
                let _ = ble_tx.send(BleCommand::Control(ControlCommand::SetTargetSpeed(kmh)));
                state::push_event(
                    state,
                    format!("Plugin `{name}`: set speed {:.1} mph", units::kmh_to_mph(kmh)),
                );
            }
            None => {
                state::push_event(state, format!("Plugin `{name}`: set_speed requires `kmh`"));
            }
        },
        "start" | "resume" => {
            let _ = ble_tx.send(BleCommand::Control(ControlCommand::StartOrResume));
            state::push_event(state, format!("Plugin `{name}`: start"));
        }
        "pause" => {
            let _ = ble_tx.send(BleCommand::Control(ControlCommand::Pause));
            state::push_event(state, format!("Plugin `{name}`: pause"));
        }
        "stop" => {
            let _ = ble_tx.send(BleCommand::Control(ControlCommand::Stop));
            state::push_event(state, format!("Plugin `{name}`: stop"));
        }
        "log" | "status" => {
            if let Some(message) = value.get("message").and_then(Value::as_str) {
                plugin.last_message = Some(message.to_string());
                plugin.last_error = None;
            }
        }
        other => {
            let msg = format!("unknown command `{other}`");
            plugin.last_error = Some(msg.clone());
            state::push_event(state, format!("Plugin `{name}`: {msg}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ftms::TreadmillData;

    #[test]
    fn state_message_tracks_metrics() {
        let mut snap = PadState {
            connection: ConnectionState::Connected,
            control_probed: true,
            vendor_control: true,
            target_speed: 3.2,
            today_distance_m: 2450,
            today_elapsed_s: 2100,
            data: TreadmillData {
                speed_kmh: Some(3.2),
                total_distance_m: Some(1330),
                elapsed_s: Some(1580),
                total_energy_kcal: Some(92),
                ..Default::default()
            },
            ..Default::default()
        };
        let (key1, payload) = build_state_message(&snap);
        let v: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(v["type"], "state");
        assert_eq!(v["connected"], true);
        assert_eq!(v["control_ready"], true);
        assert_eq!(v["speed_kmh"], 3.2);
        assert_eq!(v["distance_m"], 1330);
        assert_eq!(v["distance_km"], 1.33);
        assert_eq!(v["elapsed_s"], 1580);
        assert_eq!(v["energy_kcal"], 92);
        assert_eq!(v["today_distance_m"], 2450);
        assert_eq!(v["today_elapsed_s"], 2100);
        assert_eq!(v["target_speed_kmh"], 3.2);
        assert_eq!(v["speed_mph"], 2.0);
        assert_eq!(v["distance_mi"], 0.83);
        assert_eq!(v["today_distance_mi"], 1.52);
        assert_eq!(v["target_speed_mph"], 2.0);

        // Changing a metric changes the change-detection key.
        snap.data.speed_kmh = Some(3.3);
        let (key2, _) = build_state_message(&snap);
        assert_ne!(key1, key2);

        // Read-only mode advertises control_ready = false.
        snap.control_allowed = false;
        let (_, payload) = build_state_message(&snap);
        let v: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(v["control_ready"], false);
    }

    #[test]
    fn discovers_nested_and_flat_manifests() {
        let base = std::env::temp_dir().join(format!("walkingpad-plugins-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("nested")).unwrap();
        fs::write(
            base.join("nested/plugin.json"),
            r#"{"name":"nested","command":["python3","x.py"]}"#,
        )
        .unwrap();
        fs::write(
            base.join("flat.json"),
            r#"{"name":"flat","command":["true"],"enabled":false}"#,
        )
        .unwrap();
        fs::write(base.join("broken.json"), "{not json").unwrap();

        let (found, warnings) = discover(&base);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1.name, "nested");
        assert_eq!(warnings.len(), 1);
        let _ = fs::remove_dir_all(&base);
    }
}
