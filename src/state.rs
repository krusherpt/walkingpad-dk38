//! Shared application state between the BLE task, Discord task and GUI.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::ftms::{MachineFeatures, TreadmillData};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionState {
    Disconnected,
    Scanning,
    Connecting,
    Connected,
    Reconnecting,
}

impl ConnectionState {
    pub fn label(self) -> &'static str {
        match self {
            ConnectionState::Disconnected => "Disconnected",
            ConnectionState::Scanning => "Scanning…",
            ConnectionState::Connecting => "Connecting…",
            ConnectionState::Connected => "Connected",
            ConnectionState::Reconnecting => "Reconnecting…",
        }
    }

    pub fn is_busy(self) -> bool {
        matches!(
            self,
            ConnectionState::Scanning | ConnectionState::Connecting | ConnectionState::Reconnecting
        )
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub name: Option<String>,
    pub address: Option<String>,
    pub model: Option<String>,
    pub firmware: Option<String>,
    pub software: Option<String>,
    pub manufacturer: Option<String>,
    pub serial: Option<String>,
    pub features: Option<MachineFeatures>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeedRange {
    pub min_kmh: f64,
    pub max_kmh: f64,
    pub increment_kmh: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginStatus {
    pub name: String,
    pub description: Option<String>,
    pub running: bool,
    pub last_message: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscordState {
    pub enabled: bool,
    pub client_id: String,
    pub ipc_path: Option<String>,
    pub connected: bool,
    pub last_error: Option<String>,
    pub last_activity: Option<String>,
}

impl Default for DiscordState {
    fn default() -> Self {
        Self {
            enabled: true,
            client_id: String::new(),
            ipc_path: None,
            connected: false,
            last_error: None,
            last_activity: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PadState {
    pub connection: ConnectionState,
    /// Whether belt control is enabled for this run (telemetry-only otherwise).
    pub control_allowed: bool,
    pub device: DeviceInfo,
    pub data: TreadmillData,
    pub last_notification: Option<Instant>,
    pub speed_range: Option<SpeedRange>,
    pub control_held: bool,
    /// True when the ESLinker vendor handshake is in use (FTMS Request Control
    /// itself may be rejected even though commands work after the handshake).
    pub vendor_control: bool,
    /// True once the Control Point answered the handshake (or the 1.5 s grace
    /// period elapsed), so controls are not used before the pad is ready.
    pub control_probed: bool,
    pub target_speed: f64,
    /// Set once the user (or a remote target-speed event) chose a target, so
    /// the live belt speed stops overwriting the target.
    pub target_user_set: bool,
    /// Today's walking totals from persisted history plus the active session.
    pub today_distance_m: u32,
    pub today_elapsed_s: u64,
    /// Profile stamped onto newly recorded walking sessions.
    pub active_profile_id: String,
    pub events: VecDeque<String>,
    pub error: Option<String>,
    pub discord: DiscordState,
    pub plugins: Vec<PluginStatus>,
}

/// Default target speed: 2.0 mph (the pad's native display unit) in km/h.
pub const DEFAULT_CONTROL_SPEED: f64 = 3.218688;

impl Default for PadState {
    fn default() -> Self {
        Self {
            connection: ConnectionState::Disconnected,
            control_allowed: true,
            device: DeviceInfo::default(),
            data: TreadmillData::default(),
            last_notification: None,
            speed_range: None,
            control_held: false,
            vendor_control: false,
            control_probed: false,
            target_speed: DEFAULT_CONTROL_SPEED,
            target_user_set: false,
            today_distance_m: 0,
            today_elapsed_s: 0,
            active_profile_id: "default".to_string(),
            events: VecDeque::new(),
            error: None,
            discord: DiscordState::default(),
            plugins: Vec::new(),
        }
    }
}

impl PadState {
    /// Data age, `None` if no notification has ever been received.
    pub fn data_age(&self) -> Option<std::time::Duration> {
        self.last_notification.map(|t| t.elapsed())
    }

    pub fn is_live(&self) -> bool {
        self.connection == ConnectionState::Connected
            && self.data_age().map(|age| age.as_secs() < 15).unwrap_or(false)
    }
}

pub type SharedState = Arc<Mutex<PadState>>;

/// Append a timestamped line to the in-app event log and emit a tracing event.
pub fn push_event(state: &SharedState, message: impl AsRef<str>) {
    let msg = message.as_ref().to_string();
    tracing::info!("{msg}");
    let mut st = state.lock().unwrap();
    let line = format!("{}  {msg}", chrono::Local::now().format("%H:%M:%S"));
    st.events.push_back(line);
    while st.events.len() > 200 {
        st.events.pop_front();
    }
}

pub fn set_connection(state: &SharedState, conn: ConnectionState) {
    let mut st = state.lock().unwrap();
    st.connection = conn;
    if conn == ConnectionState::Connected {
        st.error = None;
    }
    if conn == ConnectionState::Disconnected {
        st.control_held = false;
        st.vendor_control = false;
        st.control_probed = false;
    }
}

pub fn set_error(state: &SharedState, err: impl Into<String>) {
    let err = err.into();
    tracing::warn!("{err}");
    let mut st = state.lock().unwrap();
    st.error = Some(err);
}
