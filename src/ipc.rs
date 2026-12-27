//! Local daemon IPC between the headless tracker (daemon) and the GUI client.
//!
//! The daemon owns the only BLE connection, Discord presence, session history,
//! and belt control. The GUI connects to `$XDG_RUNTIME_DIR/walkingpad-dk38.sock`
//! and exchanges newline-delimited JSON: it receives full state snapshots and
//! sends control/config commands. The GUI never opens BLE and exiting the GUI
//! does not interrupt tracking.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;

use crate::ble::BleCommand;
use crate::ftms::ControlCommand;
use crate::state::{
    ConnectionState, DeviceInfo, DiscordState, PadState, PluginStatus, SharedState, SpeedRange,
};
use crate::ftms::TreadmillData;

pub fn socket_path() -> PathBuf {
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        PathBuf::from(runtime).join("walkingpad-dk38.sock")
    } else {
        std::env::temp_dir().join(format!(
            "walkingpad-dk38-{}.sock",
            unsafe { libc::getuid() }
        ))
    }
}

/// JSON-serializable state snapshot sent by the daemon to GUI clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateSnapshot {
    pub connection: ConnectionState,
    pub control_allowed: bool,
    pub device: DeviceInfo,
    pub data: TreadmillData,
    /// Age of the newest telemetry notification at snapshot time.
    pub last_notification_age_ms: Option<u64>,
    pub speed_range: Option<SpeedRange>,
    pub control_held: bool,
    pub vendor_control: bool,
    pub control_probed: bool,
    pub target_speed: f64,
    pub target_user_set: bool,
    pub today_distance_m: u32,
    pub today_elapsed_s: u64,
    pub active_profile_id: String,
    pub events: Vec<String>,
    pub error: Option<String>,
    pub discord: DiscordState,
    pub plugins: Vec<PluginStatus>,
}

impl StateSnapshot {
    pub fn from_state(st: &PadState) -> Self {
        Self {
            connection: st.connection,
            control_allowed: st.control_allowed,
            device: st.device.clone(),
            data: st.data.clone(),
            last_notification_age_ms: st
                .last_notification
                .map(|t| t.elapsed().as_millis().min(u64::MAX as u128) as u64),
            speed_range: st.speed_range.clone(),
            control_held: st.control_held,
            vendor_control: st.vendor_control,
            control_probed: st.control_probed,
            target_speed: st.target_speed,
            target_user_set: st.target_user_set,
            today_distance_m: st.today_distance_m,
            today_elapsed_s: st.today_elapsed_s,
            active_profile_id: st.active_profile_id.clone(),
            events: st.events.iter().cloned().collect(),
            error: st.error.clone(),
            discord: st.discord.clone(),
            plugins: st.plugins.clone(),
        }
    }

    /// Apply a daemon snapshot to the GUI's local mirror of the state.
    pub fn apply_to(&self, st: &mut PadState) {
        st.connection = self.connection;
        st.control_allowed = self.control_allowed;
        st.device = self.device.clone();
        st.data = self.data.clone();
        st.last_notification = self
            .last_notification_age_ms
            .map(|age| Instant::now() - Duration::from_millis(age));
        st.speed_range = self.speed_range.clone();
        st.control_held = self.control_held;
        st.vendor_control = self.vendor_control;
        st.control_probed = self.control_probed;
        st.target_speed = self.target_speed;
        st.target_user_set = self.target_user_set;
        st.today_distance_m = self.today_distance_m;
        st.today_elapsed_s = self.today_elapsed_s;
        st.active_profile_id = self.active_profile_id.clone();
        st.events = VecDeque::from(self.events.clone());
        st.error = self.error.clone();
        st.discord = self.discord.clone();
        st.plugins = self.plugins.clone();
    }
}

/// Commands the GUI client sends to the daemon.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum ClientMsg {
    Start {
        #[serde(default)]
        target_kmh: Option<f64>,
    },
    Pause,
    Stop,
    SetSpeed {
        kmh: f64,
    },
    Connect,
    Disconnect,
    SetDiscord {
        enabled: bool,
        client_id: String,
    },
    SetActiveProfile {
        id: String,
    },
}

/// UI-facing command channel (mapped onto [`ClientMsg`] by the client task).
#[derive(Debug, Clone)]
pub enum ClientCommand {
    Control(ControlCommand),
    Connect,
    Disconnect,
    SetDiscord { enabled: bool, client_id: String },
    SetActiveProfile(String),
}

fn map_client_command(cmd: ClientCommand) -> Option<ClientMsg> {
    Some(match cmd {
        ClientCommand::Connect => ClientMsg::Connect,
        ClientCommand::Disconnect => ClientMsg::Disconnect,
        ClientCommand::SetDiscord { enabled, client_id } => {
            ClientMsg::SetDiscord { enabled, client_id }
        }
        ClientCommand::SetActiveProfile(id) => ClientMsg::SetActiveProfile { id },
        ClientCommand::Control(ControlCommand::StartOrResume) => ClientMsg::Start { target_kmh: None },
        ClientCommand::Control(ControlCommand::Pause) => ClientMsg::Pause,
        ClientCommand::Control(ControlCommand::Stop) => ClientMsg::Stop,
        ClientCommand::Control(ControlCommand::SetTargetSpeed(kmh)) => {
            ClientMsg::SetSpeed { kmh }
        }
        ClientCommand::Control(ControlCommand::RequestControl) => return None,
    })
}

fn handle_server_msg(
    msg: ClientMsg,
    state: &SharedState,
    tx: &UnboundedSender<BleCommand>,
    selector: &str,
) {
    match msg {
        ClientMsg::Start { target_kmh } => {
            if let Some(kmh) = target_kmh {
                let _ = tx.send(BleCommand::Control(ControlCommand::SetTargetSpeed(kmh)));
            }
            let _ = tx.send(BleCommand::Control(ControlCommand::StartOrResume));
        }
        ClientMsg::Pause => {
            let _ = tx.send(BleCommand::Control(ControlCommand::Pause));
        }
        ClientMsg::Stop => {
            let _ = tx.send(BleCommand::Control(ControlCommand::Stop));
        }
        ClientMsg::SetSpeed { kmh } => {
            let _ = tx.send(BleCommand::Control(ControlCommand::SetTargetSpeed(kmh)));
        }
        ClientMsg::Connect => {
            let _ = tx.send(BleCommand::Connect {
                device: selector.to_string(),
            });
        }
        ClientMsg::Disconnect => {
            let _ = tx.send(BleCommand::Disconnect);
        }
        ClientMsg::SetDiscord { enabled, client_id } => {
            let mut st = state.lock().unwrap();
            st.discord.enabled = enabled;
            st.discord.client_id = client_id;
        }
        ClientMsg::SetActiveProfile { id } => {
            state.lock().unwrap().active_profile_id = id;
        }
    }
}

/// Start the daemon-side Unix socket server on `rt`.
pub fn spawn_server(
    rt: &tokio::runtime::Runtime,
    state: SharedState,
    tx: UnboundedSender<BleCommand>,
    selector: String,
) -> JoinHandle<()> {
    rt.spawn(async move {
        let path = socket_path();
        if let Err(e) = remove_stale_socket(&path) {
            tracing::warn!("could not remove stale IPC socket {}: {e}", path.display());
        }
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!("IPC socket bind {} failed: {e}", path.display());
                return;
            }
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = std::fs::metadata(&path) {
                let mut perms = meta.permissions();
                perms.set_mode(0o600);
                let _ = std::fs::set_permissions(&path, perms);
            }
        }
        tracing::info!("Daemon IPC listening on {}", path.display());
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let state = state.clone();
                    let tx = tx.clone();
                    let selector = selector.clone();
                    tokio::spawn(async move {
                        if let Err(e) = client_conn(stream, state, tx, selector).await {
                            tracing::debug!("IPC client disconnected: {e:#}");
                        }
                    });
                }
                Err(e) => {
                    tracing::warn!("IPC accept failed: {e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    })
}

fn remove_stale_socket(path: &std::path::Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub fn remove_socket() {
    let _ = remove_stale_socket(&socket_path());
}

async fn client_conn(
    stream: UnixStream,
    state: SharedState,
    tx: UnboundedSender<BleCommand>,
    selector: String,
) -> Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut lines = BufReader::new(read_half).lines();
    let mut tick = tokio::time::interval(Duration::from_millis(300));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_sent = String::new();
    loop {
        tokio::select! {
            _ = tick.tick() => {
                let snap = StateSnapshot::from_state(&state.lock().unwrap());
                let line = serde_json::to_string(&snap)?;
                if line != last_sent {
                    write_half.write_all(line.as_bytes()).await?;
                    write_half.write_all(b"\n").await?;
                    last_sent = line;
                }
            }
            line = lines.next_line() => {
                let Some(line) = line? else { break; };
                if line.trim().is_empty() { continue; }
                match serde_json::from_str::<ClientMsg>(&line) {
                    Ok(msg) => handle_server_msg(msg, &state, &tx, &selector),
                    Err(e) => tracing::warn!("bad GUI IPC command: {e}"),
                }
            }
        }
    }
    Ok(())
}

/// Start the GUI-side client task: streams daemon snapshots into `state` and
/// forwards commands from `cmd_rx` to the daemon socket.
pub fn spawn_client(
    rt: &tokio::runtime::Runtime,
    state: SharedState,
    mut cmd_rx: UnboundedReceiver<ClientCommand>,
) -> JoinHandle<()> {
    rt.spawn(async move {
        loop {
            match UnixStream::connect(socket_path()).await {
                Ok(stream) => {
                    tracing::info!("Connected to walkingpad-dk38 daemon IPC");
                    let result = run_client_session(stream, &state, &mut cmd_rx).await;
                    if let Err(e) = result {
                        tracing::debug!("daemon IPC session ended: {e:#}");
                        let mut st = state.lock().unwrap();
                        st.connection = ConnectionState::Disconnected;
                        st.error = Some(format!("Daemon connection lost: {e:#}"));
                    }
                    // Keep trying to reconnect; do not exit the app.
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                Err(e) => {
                    {
                        let mut st = state.lock().unwrap();
                        st.connection = ConnectionState::Disconnected;
                        st.error = Some(
                            "Daemon not running — start walkingpad-dk38.service".to_string(),
                        );
                    }
                    tracing::debug!("daemon IPC connect failed: {e}");
                    tokio::time::sleep(Duration::from_millis(600)).await;
                }
            }
        }
    })
}

async fn run_client_session(
    stream: UnixStream,
    state: &SharedState,
    cmd_rx: &mut UnboundedReceiver<ClientCommand>,
) -> Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut lines = BufReader::new(read_half).lines();
    loop {
        tokio::select! {
            line = lines.next_line() => {
                let Some(line) = line? else {
                    return Err(anyhow::anyhow!("daemon closed the connection"));
                };
                if line.trim().is_empty() { continue; }
                let snap: StateSnapshot = serde_json::from_str(&line)
                    .context("parse daemon state snapshot")?;
                let mut st = state.lock().unwrap();
                snap.apply_to(&mut st);
                st.error = None;
            }
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else {
                    return Ok(());
                };
                if let Some(msg) = map_client_command(cmd) {
                    let mut line = serde_json::to_string(&msg)?;
                    line.push('\n');
                    write_half.write_all(line.as_bytes()).await?;
                }
            }
        }
    }
}
