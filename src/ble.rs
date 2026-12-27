//! BLE transport: scanning, connecting, notifications and FTMS control writes.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use btleplug::api::{
    Central, CharPropFlags, Characteristic, Manager as _, Peripheral as _,
    ScanFilter, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures::StreamExt;
use tokio::sync::mpsc::UnboundedReceiver;
use uuid::Uuid;

use crate::ftms::{
    self, ControlCommand, ControlResponse, MachineFeatures, SpeedRange as FtmsSpeedRange,
    TreadmillData,
};
use crate::state::{self, ConnectionState, DeviceInfo, SharedState, SpeedRange};

pub const UUID_TREADMILL_DATA: Uuid = Uuid::from_u128(0x00002acd_0000_1000_8000_00805f9b34fb);
pub const UUID_CONTROL_POINT: Uuid = Uuid::from_u128(0x00002ad9_0000_1000_8000_00805f9b34fb);
pub const UUID_MACHINE_STATUS: Uuid = Uuid::from_u128(0x00002ada_0000_1000_8000_00805f9b34fb);
pub const UUID_TRAINING_STATUS: Uuid = Uuid::from_u128(0x00002ad3_0000_1000_8000_00805f9b34fb);
pub const UUID_MACHINE_FEATURE: Uuid = Uuid::from_u128(0x00002acc_0000_1000_8000_00805f9b34fb);
pub const UUID_SPEED_RANGE: Uuid = Uuid::from_u128(0x00002ad4_0000_1000_8000_00805f9b34fb);
pub const UUID_MANUFACTURER_NAME: Uuid = Uuid::from_u128(0x00002a29_0000_1000_8000_00805f9b34fb);
pub const UUID_MODEL_NUMBER: Uuid = Uuid::from_u128(0x00002a24_0000_1000_8000_00805f9b34fb);
pub const UUID_SERIAL_NUMBER: Uuid = Uuid::from_u128(0x00002a25_0000_1000_8000_00805f9b34fb);
pub const UUID_FIRMWARE_REVISION: Uuid = Uuid::from_u128(0x00002a26_0000_1000_8000_00805f9b34fb);
pub const UUID_SOFTWARE_REVISION: Uuid = Uuid::from_u128(0x00002a28_0000_1000_8000_00805f9b34fb);
/// Huawei/ESLinker FTMS unlock channel advertised inside the FTMS service tree.
pub const UUID_ODM_CONTROL: Uuid = Uuid::from_u128(0xd18d2c10_c44c_11e8_a355_529269fb1459);
/// ESLinker/YIJIAN vendor treadmill service (0xFFF0): notify FFF1, write FFF2.
pub const UUID_VENDOR_NOTIFY: Uuid = Uuid::from_u128(0x0000fff1_0000_1000_8000_00805f9b34fb);
pub const UUID_VENDOR_WRITE: Uuid = Uuid::from_u128(0x0000fff2_0000_1000_8000_00805f9b34fb);

// Frames from the Besyfit YJ-mill protocol (FF0/FFF1/FFF2).
const VENDOR_HANDSHAKE: [u8; 3] = [0x08, 0x01, 0x01];
const VENDOR_UNLOCK: [u8; 6] = [0x08, 0x04, 0x01, 0x00, 0x00, 0x01];
const VENDOR_SPEED_QUERY: [u8; 3] = [0x09, 0x01, 0x01];

#[derive(Debug, Clone)]
pub struct BleOptions {
    /// Name prefix (`ESLinker`) or Bluetooth address (`3B:B9:37:C5:B3:65`).
    pub device: String,
    pub auto_connect: bool,
    /// Allow control writes at all. When false the connection is read-only.
    pub allow_control: bool,
    /// Start the vendor handshake immediately on connect (used by `--command`).
    pub eager_control: bool,
}

#[derive(Debug, Clone)]
pub enum BleCommand {
    Connect { device: String },
    Disconnect,
    Control(ControlCommand),
}

struct Connected {
    peripheral: Peripheral,
    name: Option<String>,
    treadmill: Characteristic,
    control: Characteristic,
    odm: Option<Characteristic>,
    vendor_notify: Option<Characteristic>,
    vendor_write: Option<Characteristic>,
    status: Option<Characteristic>,
    training: Option<Characteristic>,
}

pub async fn run(state: SharedState, mut cmd_rx: UnboundedReceiver<BleCommand>, opts: BleOptions) {
    let mut desired = opts.auto_connect;
    let mut selector = opts.device.clone();
    let mut attempts: u32 = 0;

    loop {
        if !desired {
            state::set_connection(&state, ConnectionState::Disconnected);
            match cmd_rx.recv().await {
                Some(BleCommand::Connect { device }) => {
                    selector = device;
                    desired = true;
                    attempts = 0;
                    state::push_event(&state, format!("Connecting to {selector}"));
                }
                Some(BleCommand::Disconnect) | Some(BleCommand::Control(_)) => continue,
                None => break,
            }
        }

        state::set_connection(
            &state,
            if attempts == 0 {
                ConnectionState::Scanning
            } else {
                ConnectionState::Reconnecting
            },
        );

        match connect(&state, &selector).await {
            Ok(conn) => {
                attempts = 0;
                connected_loop(
                    &state,
                    conn,
                    &mut cmd_rx,
                    &mut desired,
                    &mut selector,
                    opts.allow_control,
                    opts.eager_control,
                )
                .await;
            }
            Err(e) => {
                attempts = attempts.saturating_add(1);
                state::set_error(&state, format!("Bluetooth: {e:#}"));
            }
        }

        if !desired {
            continue;
        }

        // Wait before the next scan/connect attempt, staying responsive to commands.
        let wait = if attempts <= 1 {
            Duration::from_millis(1500)
        } else {
            Duration::from_secs(3)
        };
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => break,
                msg = cmd_rx.recv() => match msg {
                    Some(BleCommand::Connect { device }) => {
                        selector = device;
                        desired = true;
                        attempts = 0;
                        break;
                    }
                    Some(BleCommand::Disconnect) => {
                        desired = false;
                        break;
                    }
                    Some(BleCommand::Control(_)) => {}
                    None => return,
                },
            }
        }
    }
}

async fn connect(state: &SharedState, selector: &str) -> Result<Connected> {
    let manager = Manager::new()
        .await
        .context("initialising Bluetooth (is bluetoothd running?)")?;
    let adapters = manager
        .adapters()
        .await
        .context("listing Bluetooth adapters")?;
    let central: Adapter = adapters
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("no Bluetooth adapter found"))?;

    let mut events = central.events().await?;
    central.start_scan(ScanFilter::default()).await.ok();

    let scan_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut chosen: Option<Peripheral> = None;
    let mut last_props = None;

    loop {
        if let Some((peripheral, props)) = find_match(&central, selector).await? {
            chosen = Some(peripheral);
            last_props = props;
            break;
        }
        if tokio::time::Instant::now() >= scan_deadline {
            break;
        }
        let _ = tokio::time::timeout(Duration::from_millis(400), events.next()).await;
    }
    let _ = central.stop_scan().await;

    let peripheral =
        chosen.ok_or_else(|| anyhow!("no device matching `{selector}` found (is the pad awake?)"))?;
    let props = match last_props {
        Some(p) => Some(p),
        None => peripheral.properties().await.ok().flatten(),
    };

    let name = props
        .as_ref()
        .and_then(|p| p.local_name.clone().or_else(|| p.advertisement_name.clone()));
    let address = props
        .as_ref()
        .map(|p| p.address.to_string())
        .unwrap_or_else(|| peripheral.address().to_string());

    state::set_connection(state, ConnectionState::Connecting);
    peripheral
        .connect()
        .await
        .with_context(|| format!("BLE connect to {address}"))?;
    peripheral
        .discover_services()
        .await
        .context("GATT service discovery")?;

    let chars: Vec<Characteristic> = peripheral.characteristics().into_iter().collect();
    let find = |uuid: Uuid| chars.iter().find(|c| c.uuid == uuid).cloned();

    let treadmill = find(UUID_TREADMILL_DATA)
        .ok_or_else(|| anyhow!("device has no FTMS Treadmill Data (0x2ACD) characteristic"))?;
    let control = find(UUID_CONTROL_POINT)
        .ok_or_else(|| anyhow!("device has no FTMS Control Point (0x2AD9) characteristic"))?;

    let mut info = DeviceInfo {
        name: name.clone(),
        address: Some(address.clone()),
        ..Default::default()
    };
    info.model = read_string(&peripheral, &find, UUID_MODEL_NUMBER).await;
    info.firmware = read_string(&peripheral, &find, UUID_FIRMWARE_REVISION).await;
    info.software = read_string(&peripheral, &find, UUID_SOFTWARE_REVISION).await;
    info.manufacturer = read_string(&peripheral, &find, UUID_MANUFACTURER_NAME).await;
    info.serial = read_string(&peripheral, &find, UUID_SERIAL_NUMBER).await;

    let mut speed_range = None;
    if let Some(c) = find(UUID_SPEED_RANGE) {
        if let Ok(bytes) = peripheral.read(&c).await {
            if let Ok(r) = FtmsSpeedRange::parse(&bytes) {
                speed_range = Some(SpeedRange {
                    min_kmh: r.min_kmh,
                    max_kmh: r.max_kmh,
                    increment_kmh: r.increment_kmh,
                });
            }
        }
    }
    if let Some(c) = find(UUID_MACHINE_FEATURE) {
        if let Ok(bytes) = peripheral.read(&c).await {
            info.features = MachineFeatures::parse(&bytes).ok();
        }
    }

    {
        let mut st = state.lock().unwrap();
        st.device = info;
        st.speed_range = speed_range;
        st.control_held = false;
        st.vendor_control = false;
        st.control_probed = false;
        st.target_user_set = false;
        st.data = TreadmillData::default();
        st.last_notification = None;
    }

    state::push_event(
        state,
        format!(
            "Connected to {} ({})",
            name.as_deref().unwrap_or("device"),
            address
        ),
    );

    Ok(Connected {
        peripheral,
        name,
        treadmill,
        control,
        odm: find(UUID_ODM_CONTROL),
        vendor_notify: find(UUID_VENDOR_NOTIFY),
        vendor_write: find(UUID_VENDOR_WRITE),
        status: find(UUID_MACHINE_STATUS),
        training: find(UUID_TRAINING_STATUS),
    })
}

async fn find_match(
    central: &Adapter,
    selector: &str,
) -> Result<Option<(Peripheral, Option<btleplug::api::PeripheralProperties>)>> {
    let selector = selector.trim();
    if selector.is_empty() {
        return Ok(None);
    }
    let want_addr = selector.parse::<btleplug::api::BDAddr>().ok();
    let want_name = selector.to_lowercase();

    for peripheral in central.peripherals().await? {
        let props = match peripheral.properties().await {
            Ok(Some(props)) => props,
            _ => continue,
        };
        let addr_match = want_addr.map(|a| props.address == a).unwrap_or(false);
        if addr_match {
            return Ok(Some((peripheral, Some(props))));
        }
        if want_addr.is_none() {
            let name_match = props
                .local_name
                .as_deref()
                .or(props.advertisement_name.as_deref())
                .map(|n| n.to_lowercase().contains(&want_name))
                .unwrap_or(false);
            if name_match {
                return Ok(Some((peripheral, Some(props))));
            }
        }
    }
    Ok(None)
}

async fn read_string(
    peripheral: &Peripheral,
    find: &impl Fn(Uuid) -> Option<Characteristic>,
    uuid: Uuid,
) -> Option<String> {
    let c = find(uuid)?;
    if !c.properties.contains(CharPropFlags::READ) {
        return None;
    }
    let value = peripheral.read(&c).await.ok()?;
    let text = String::from_utf8_lossy(&value)
        .trim_matches('\0')
        .trim()
        .to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

async fn connected_loop(
    state: &SharedState,
    conn: Connected,
    cmd_rx: &mut UnboundedReceiver<BleCommand>,
    desired: &mut bool,
    selector: &mut String,
    allow_control: bool,
    eager_control: bool,
) {
    let Connected {
        peripheral,
        name,
        treadmill,
        control,
        odm,
        vendor_notify,
        vendor_write,
        status,
        training,
    } = conn;

    state::set_connection(state, ConnectionState::Connected);

    let mut notif = match peripheral.notifications().await {
        Ok(n) => n,
        Err(e) => {
            state::set_error(state, format!("notifications: {e:#}"));
            return;
        }
    };

    if let Err(e) = peripheral.subscribe(&treadmill).await {
        state::set_error(state, format!("subscribe Treadmill Data: {e:#}"));
        return;
    }
    tokio::time::sleep(Duration::from_millis(60)).await;
    if let Err(e) = peripheral.subscribe(&control).await {
        state::set_error(state, format!("subscribe Control Point: {e:#}"));
        return;
    }
    if let Some(c) = &status {
        tokio::time::sleep(Duration::from_millis(60)).await;
        if let Err(e) = peripheral.subscribe(c).await {
            tracing::debug!("subscribe Machine Status failed: {e:#}");
        }
    }
    if let Some(c) = &training {
        tokio::time::sleep(Duration::from_millis(60)).await;
        if let Err(e) = peripheral.subscribe(c).await {
            tracing::debug!("subscribe Training Status failed: {e:#}");
        }
    }
    if let Some(c) = &vendor_notify {
        tokio::time::sleep(Duration::from_millis(60)).await;
        if let Err(e) = peripheral.subscribe(c).await {
            tracing::debug!("subscribe vendor notify FFF1 failed: {e:#}");
        }
    }

    // ESLinker pads expose a vendor control service (FFF0/FFF1/FFF2) that the
    // Besyfit app actually uses for speed control; the FTMS Control Point
    // rejects commands with 0x05. When present, drive control over FFF2 while
    // keeping FTMS for rich telemetry.
    let vendor_mode = vendor_notify.is_some() && vendor_write.is_some();
    if vendor_mode {
        // The FTMS speed range on this pad reports 0.5–4.0 km/h in its GATT
        // attribute, but the vendor speed byte is in 0.1 mph steps and the pad
        // itself supports 0.5–4.0 mph (matching its 7-segment display). Use
        // the vendor range for control/GUI bounds.
        let mut st = state.lock().unwrap();
        st.speed_range = Some(SpeedRange {
            min_kmh: crate::units::mph_to_kmh(0.5),
            max_kmh: crate::units::mph_to_kmh(4.0),
            increment_kmh: crate::units::mph_to_kmh(0.1),
        });
    }

    // Huawei/ESLinker FTMS pads advertise manufacturer data 01 05 00 ff ff and
    // expose d18d2c10-c44c-11e8-a355-529269fb1459. The official app unlocks the
    // FTMS Control Point by writing an 8-byte frame derived from the 6-hex
    // suffix of the device name ([0x01, 0x00, nibble, nibble, ...], each hex
    // character as its own byte, 0..15) twice with a 1800 ms gap.
    //
    // The unlock is driven from the tick branch below rather than blocking the
    // loop so Treadmill Data notifications are processed immediately while the
    // ~4 s handshake runs.
    let unlock_frame = if vendor_mode || !allow_control {
        None
    } else {
        odm.as_ref()
            .and_then(|_| huawei_unlock_frame(name.as_deref().unwrap_or("")))
    };
    if allow_control && !vendor_mode && odm.is_some() && unlock_frame.is_none() {
        state::push_event(
            state,
            format!(
                "d18d2c10 unlock characteristic present but device name `{}` has no 6-hex suffix",
                name.as_deref().unwrap_or("")
            ),
        );
    } else if allow_control && !vendor_mode && unlock_frame.is_some() {
        let suffix: String = name
            .as_deref()
            .unwrap_or("")
            .chars()
            .rev()
            .take(6)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        state::push_event(
            state,
            format!("Huawei FTMS unlock: will write name-suffix frame for `{suffix}` twice (1.8 s apart)"),
        );
    }

    let mut handshake_stage: u8 = 0;
    let mut handshake_at = Instant::now() + Duration::from_millis(1800);
    let mut unlock_writes = 0u8;
    let mut control_ack_deadline: Option<Instant> = None;
    let mut last_link_check = Instant::now();

    // Vendor (FFF1/FFF2) control state.
    let mut vendor_unlocked = false;
    // `Some(t)` schedules the next handshake attempt. None means control is
    // disallowed or waiting for the first user command (lazy engagement).
    let mut vendor_next_handshake: Option<Instant> =
        if vendor_mode && allow_control && eager_control {
            Some(Instant::now() + Duration::from_millis(300))
        } else {
            None
        };
    let mut pending_controls: VecDeque<ControlCommand> = VecDeque::new();
    let mut vendor_send_enabled = false;
    let mut vendor_user_halted = false;
    let mut vendor_last_keepalive = Instant::now() - Duration::from_secs(1);
    let mut vendor_last_raw: Option<u8> = None;
    // Metrics integration for vendor-only telemetry (FTMS goes silent once the
    // vendor handshake engages).
    let mut vendor_last_speed_frame: Option<Instant> = None;
    let mut vendor_actual_kmh: Option<f64> = None;
    let mut vendor_started_at: Option<Instant> = None;
    let mut vendor_metric_last_tick = Instant::now();
    let mut vendor_last_running = false;
    let mut vendor_elapsed_s = 0.0f64;
    let mut vendor_distance_m = 0.0f64;
    let mut vendor_energy_kcal = 0.0f64;

    if vendor_mode {
        if allow_control && eager_control {
            state::push_event(
                state,
                "ESLinker vendor control service found (FFF1/FFF2) — starting handshake",
            );
        } else if allow_control {
            state::push_event(
                state,
                "Telemetry connected; belt control is on standby (engages on first command)",
            );
        }
    } else if allow_control && unlock_frame.is_none() {
        // Non-Huawei FTMS pads have no unlock channel: request control right away.
        match ControlCommand::RequestControl.encode() {
            Ok(bytes) => match write_control(&peripheral, &control, &bytes).await {
                Ok(()) => {
                    control_ack_deadline = Some(Instant::now() + Duration::from_millis(1500));
                }
                Err(e) => {
                    state::push_event(state, format!("Request control write failed: {e:#}"));
                    state.lock().unwrap().control_probed = true;
                }
            },
            Err(e) => tracing::warn!("encode RequestControl: {e:#}"),
        }
    }

    let mut pending_speed: Option<f64> = None;
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            biased;
            _ = tick.tick() => {
                let now = Instant::now();
                if now.duration_since(last_link_check) >= Duration::from_secs(1) {
                    last_link_check = now;
                    if !peripheral.is_connected().await.unwrap_or(false) {
                        state::push_event(state, "Bluetooth link lost");
                        break;
                    }
                }

                if vendor_mode {
                    if let Some(vw) = &vendor_write {
                        if !vendor_unlocked {
                            if let Some(at) = vendor_next_handshake {
                                if now >= at {
                                    vendor_next_handshake = Some(now + Duration::from_secs(2));
                                    match write_vendor(&peripheral, vw, &VENDOR_HANDSHAKE).await {
                                        Ok(()) => tracing::debug!("vendor handshake sent"),
                                        Err(e) => state::push_event(state, format!("Vendor handshake write failed: {e:#}")),
                                    }
                                }
                            }
                        } else {
                            while let Some(cmd) = pending_controls.pop_front() {
                                run_vendor_command(
                                    state,
                                    &peripheral,
                                    vw,
                                    cmd,
                                    &mut vendor_send_enabled,
                                    &mut vendor_user_halted,
                                    &mut vendor_last_keepalive,
                                )
                                .await;
                            }
                            if vendor_send_enabled
                                && now.duration_since(vendor_last_keepalive) >= Duration::from_millis(450)
                            {
                                let target = state.lock().unwrap().target_speed;
                                let raw = vendor_speed_raw(target);
                                let _ = write_vendor(&peripheral, vw, &[0x01, 0x01, raw]).await;
                                let _ = write_vendor(&peripheral, vw, &[0x04, 0x01, 0x00]).await;
                                vendor_last_keepalive = now;
                                if vendor_last_raw != Some(raw) {
                                    vendor_last_raw = Some(raw);
                                    tracing::debug!(
                                        "vendor speed keepalive raw={raw} ({:.1} mph)",
                                        crate::units::kmh_to_mph(target)
                                    );
                                }
                            }
                            // The pad usually sends `0xE0` speed frames only when its speed
                            // changes and stops FTMS telemetry once the vendor link is
                            // unlocked. Integrate the belt's running time/distance/energy
                            // on our own tick so Start/Pause/Stop does not freeze tracking.
                            let running = vendor_send_enabled
                                && !vendor_user_halted
                                && state.lock().unwrap().target_speed > 0.01;
                            if running != vendor_last_running {
                                vendor_last_running = running;
                                tracing::info!(
                                    "vendor running={running} (send={vendor_send_enabled}, halted={vendor_user_halted})"
                                );
                            }
                            let dt = now
                                .duration_since(vendor_metric_last_tick)
                                .as_secs_f64()
                                .clamp(0.0, 2.0);
                            vendor_metric_last_tick = now;
                            if running {
                                if vendor_started_at.is_none() {
                                    vendor_started_at = Some(now);
                                }
                                let target = state.lock().unwrap().target_speed;
                                let recent_actual = vendor_last_speed_frame.filter(|t| {
                                    now.duration_since(*t) <= Duration::from_millis(2500)
                                });
                                let speed = match (recent_actual, vendor_actual_kmh, vendor_started_at) {
                                    (Some(_), Some(actual), _) => actual,
                                    (_, _, Some(started))
                                        if now.duration_since(started) >= Duration::from_secs(3) =>
                                    {
                                        target
                                    }
                                    _ => 0.0,
                                };
                                let mut st = state.lock().unwrap();
                                st.data.speed_kmh = Some(speed);
                                if speed > 0.01 {
                                    st.last_notification = Some(now);
                                }
                                ftms::apply_vendor_metrics(
                                    &mut st.data,
                                    &mut vendor_elapsed_s,
                                    &mut vendor_distance_m,
                                    &mut vendor_energy_kcal,
                                    speed,
                                    dt,
                                );
                            } else if vendor_unlocked && vendor_user_halted {
                                vendor_started_at = None;
                                vendor_last_speed_frame = None;
                                vendor_actual_kmh = None;
                                let mut st = state.lock().unwrap();
                                st.data.speed_kmh = Some(0.0);
                            }
                        }
                    }
                } else if let (Some(odm_char), Some(frame)) = (&odm, &unlock_frame) {
                    if handshake_stage < 3 && now >= handshake_at {
                        match handshake_stage {
                            0 => {
                                match write_raw(&peripheral, odm_char, frame).await {
                                    Ok(()) => unlock_writes += 1,
                                    Err(e) => state::push_event(state, format!("Huawei unlock write 1 failed: {e:#}")),
                                }
                                handshake_stage = 1;
                                handshake_at = now + Duration::from_millis(1800);
                            }
                            1 => {
                                match write_raw(&peripheral, odm_char, frame).await {
                                    Ok(()) => unlock_writes += 1,
                                    Err(e) => state::push_event(state, format!("Huawei unlock write 2 failed: {e:#}")),
                                }
                                if unlock_writes == 2 {
                                    state.lock().unwrap().vendor_control = true;
                                }
                                handshake_stage = 2;
                                handshake_at = now + Duration::from_millis(400);
                            }
                            2 => {
                                match ControlCommand::RequestControl.encode() {
                                    Ok(bytes) => match write_control(&peripheral, &control, &bytes).await {
                                        Ok(()) => {
                                            control_ack_deadline = Some(now + Duration::from_millis(1500));
                                        }
                                        Err(e) => {
                                            state::push_event(state, format!("Request control write failed: {e:#}"));
                                            state.lock().unwrap().control_probed = true;
                                        }
                                    },
                                    Err(e) => tracing::warn!("encode RequestControl: {e:#}"),
                                }
                                handshake_stage = 3;
                            }
                            _ => {}
                        }
                    }
                }

                if let Some(deadline) = control_ack_deadline {
                    if now >= deadline {
                        control_ack_deadline = None;
                        let mut st = state.lock().unwrap();
                        if !st.control_probed {
                            st.control_probed = true;
                            let msg = if st.vendor_control {
                                "No Control Point answer after 1.5 s — continuing with the vendor handshake"
                            } else {
                                "No Control Point answer after 1.5 s — controls may be rejected"
                            };
                            drop(st);
                            state::push_event(state, msg);
                        }
                    }
                }
            }
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else {
                    let _ = peripheral.disconnect().await;
                    return;
                };
                match cmd {
                    BleCommand::Disconnect => {
                        *desired = false;
                        let _ = peripheral.disconnect().await;
                        state::push_event(state, "Disconnected");
                        return;
                    }
                    BleCommand::Connect { device } => {
                        *selector = device;
                        *desired = true;
                        let _ = peripheral.disconnect().await;
                        return;
                    }
                    BleCommand::Control(cmd) => {
                        if !allow_control {
                            state::push_event(
                                state,
                                format!("Control ignored — read-only mode ({})", cmd.label()),
                            );
                        } else if vendor_mode {
                            if vendor_unlocked {
                                if let Some(vw) = &vendor_write {
                                    run_vendor_command(
                                        state,
                                        &peripheral,
                                        vw,
                                        cmd,
                                        &mut vendor_send_enabled,
                                        &mut vendor_user_halted,
                                        &mut vendor_last_keepalive,
                                    )
                                    .await;
                                }
                            } else {
                                if vendor_next_handshake.is_none() {
                                    vendor_next_handshake =
                                        Some(Instant::now() + Duration::from_millis(50));
                                    state::push_event(
                                        state,
                                        "Control requested — engaging ESLinker vendor link",
                                    );
                                }
                                pending_controls.push_back(cmd);
                            }
                        } else {
                            match cmd {
                                ControlCommand::SetTargetSpeed(kmh) => {
                                    let (min, max) = speed_bounds(state);
                                    let kmh = kmh.clamp(min, max);
                                    {
                                        let mut st = state.lock().unwrap();
                                        st.target_speed = kmh;
                                        st.target_user_set = true;
                                    }
                                    let moving = state.lock().unwrap().data.speed_kmh() > 0.01;
                                    if moving {
                                        send_control(state, &peripheral, &control, cmd).await;
                                        pending_speed = None;
                                    } else {
                                        pending_speed = Some(kmh);
                                        state::push_event(
                                            state,
                                            format!(
                                                "Target speed {:.1} mph queued — applies when the belt moves",
                                                crate::units::kmh_to_mph(kmh)
                                            ),
                                        );
                                    }
                                }
                                ControlCommand::StartOrResume => {
                                    send_control(state, &peripheral, &control, cmd).await;
                                    let target = state.lock().unwrap().target_speed;
                                    pending_speed = Some(target);
                                }
                                other => {
                                    send_control(state, &peripheral, &control, other).await;
                                }
                            }
                        }
                    },
                }
            }
            note = notif.next() => {
                let Some(note) = note else {
                    state::push_event(state, "Notification stream ended");
                    break;
                };
                if Some(note.uuid) == vendor_notify.as_ref().map(|c| c.uuid) {
                    let b = &note.value;
                    if b.first() == Some(&0x08) {
                        // Pad asks for the unlock frame; reply with unlock + speed limit query.
                        if allow_control {
                            if let Some(vw) = &vendor_write {
                                let _ = write_vendor(&peripheral, vw, &VENDOR_UNLOCK).await;
                                tokio::time::sleep(Duration::from_millis(120)).await;
                                let _ = write_vendor(&peripheral, vw, &VENDOR_SPEED_QUERY).await;
                                tracing::debug!("vendor unlock frame sent");
                            }
                        }
                    } else if !b.is_empty() {
                        if allow_control && !vendor_unlocked {
                            vendor_unlocked = true;
                            vendor_next_handshake = None;
                            let (prior_elapsed, prior_distance, prior_energy) = {
                                let mut st = state.lock().unwrap();
                                st.vendor_control = true;
                                st.control_probed = true;
                                // The handshake resets the pad's own counters, but keep
                                // the app's session going: seed vendor integration from
                                // the counters observed before control was engaged so
                                // history/Discord see one continuous session.
                                let prior_elapsed = st.data.elapsed_s.unwrap_or(0) as f64;
                                let prior_distance =
                                    st.data.total_distance_m.unwrap_or(0) as f64;
                                let prior_energy =
                                    st.data.total_energy_kcal.unwrap_or(0) as f64;
                                st.data.speed_kmh = Some(0.0);
                                (prior_elapsed, prior_distance, prior_energy)
                            };
                            vendor_last_speed_frame = None;
                            vendor_actual_kmh = None;
                            vendor_started_at = None;
                            vendor_metric_last_tick = Instant::now();
                            vendor_elapsed_s = prior_elapsed;
                            vendor_distance_m = prior_distance;
                            vendor_energy_kcal = prior_energy;
                            state::push_event(
                                state,
                                "ESLinker vendor link unlocked — control ready (session counters continued)",
                            );
                        }
                        match b[0] {
                            0xE0 if b.len() >= 3 => {
                                // Vendor speed frame: raw = mph * 10; convert to km/h.
                                let mph = b[2] as f64 / 10.0;
                                let kmh = crate::units::mph_to_kmh(mph);
                                tracing::debug!("vendor speed frame raw={} ({mph:.1} mph)", b[2]);
                                let now = Instant::now();
                                vendor_last_speed_frame = Some(now);
                                vendor_actual_kmh = Some(kmh);
                                let mut st = state.lock().unwrap();
                                if !st.target_user_set && kmh > 0.01 {
                                    st.target_speed = kmh;
                                }
                                // Metrics are integrated by the 200 ms tick; only record
                                // the pad-reported speed here.
                                if vendor_unlocked && st.data.speed_kmh.is_none() {
                                    st.data.speed_kmh = Some(kmh);
                                }
                                st.last_notification = Some(now);
                            }
                            0x09 if b.len() >= 4 => {
                                // Vendor speed range reply: 09 02 min max, in 0.1 mph.
                                let min_mph = b[2] as f64 / 10.0;
                                let max_mph = b[3] as f64 / 10.0;
                                if min_mph > 0.0 && max_mph > min_mph {
                                    let mut st = state.lock().unwrap();
                                    st.speed_range = Some(SpeedRange {
                                        min_kmh: crate::units::mph_to_kmh(min_mph),
                                        max_kmh: crate::units::mph_to_kmh(max_mph),
                                        increment_kmh: crate::units::mph_to_kmh(0.1),
                                    });
                                }
                                tracing::debug!("vendor speed range {min_mph:.1}–{max_mph:.1} mph");
                            }
                            0xE1 if b.len() >= 3 => tracing::debug!("vendor incline frame raw={}", b[2]),
                            0x05 => tracing::debug!("vendor status frame: {:02x?}", b),
                            _ => {}
                        }
                    }
                } else if note.uuid == treadmill.uuid {
                    match TreadmillData::parse(&note.value) {
                        Ok(data) => {
                            let vendor_owner = vendor_mode && allow_control && vendor_unlocked;
                            if vendor_owner {
                                // Once the vendor link is active the pad stops FTMS
                                // telemetry; ignore any late/stale FTMS frames so they
                                // cannot reset the vendor-mode distance/time counters.
                                tracing::debug!("ignoring FTMS treadmill notification in vendor control mode");
                            } else {
                                let live_speed = data.speed_kmh();
                                let moving = live_speed > 0.01;
                                {
                                    let mut st = state.lock().unwrap();
                                    if !st.target_user_set && live_speed > 0.01 {
                                        // Follow the belt's current speed until the user picks a target.
                                        st.target_speed = live_speed;
                                    }
                                    st.data = data;
                                    st.last_notification = Some(Instant::now());
                                }
                                if moving {
                                    if let Some(target) = pending_speed.take() {
                                        let cmd = ControlCommand::SetTargetSpeed(target);
                                        if let Ok(bytes) = cmd.encode() {
                                            match write_command_sequence(&peripheral, &control, &bytes).await {
                                                Ok(()) => state::push_event(
                                                    state,
                                                    format!(
                                                        "Sent target speed {:.1} mph",
                                                        crate::units::kmh_to_mph(target)
                                                    ),
                                                ),
                                                Err(e) => {
                                                    pending_speed = Some(target);
                                                    state::push_event(state, format!("set target speed failed: {e:#}"));
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        Err(e) => tracing::warn!("bad Treadmill Data {:02x?}: {e}", note.value),
                    }
                } else if note.uuid == control.uuid {
                    if let Some(resp) = ControlResponse::parse(&note.value) {
                        control_ack_deadline = None;
                        let name = ftms::control_opcode_name(resp.request_opcode);
                        let success = resp.is_success();
                        {
                            let mut st = state.lock().unwrap();
                            st.control_probed = true;
                        }
                        if success {
                            {
                                let mut st = state.lock().unwrap();
                                st.control_held = true;
                            }
                            state::push_event(state, format!("Control point: {name} → success"));
                        } else {
                            let quiet = {
                                let mut st = state.lock().unwrap();
                                if resp.request_opcode == 0x00 {
                                    st.control_held = false;
                                }
                                resp.request_opcode == 0x00 && st.vendor_control
                            };
                            if !quiet {
                                state::push_event(state, format!("Control point: {name} → {} (0x{:02x})", resp.result_label(), resp.result_code));
                            }
                            if resp.result_code == 0x05 && resp.request_opcode != 0x00 {
                                // Permission lost: request control again.
                                if let Ok(bytes) = ControlCommand::RequestControl.encode() {
                                    let _ = write_control(&peripheral, &control, &bytes).await;
                                }
                            }
                        }
                    } else {
                        tracing::debug!("Control Point raw: {:02x?}", note.value);
                    }
                } else if Some(note.uuid) == status.as_ref().map(|c| c.uuid) {
                    if let Some(text) = ftms::describe_machine_status(&note.value) {
                        state::push_event(state, format!("Pad: {text}"));
                        if note.value.first() == Some(&0x04) && note.value.len() >= 3 {
                            let kmh = u16::from_le_bytes([note.value[1], note.value[2]]) as f64 / 100.0;
                            let mut st = state.lock().unwrap();
                            st.target_speed = kmh;
                            st.target_user_set = true;
                        }
                    }
                } else if Some(note.uuid) == training.as_ref().map(|c| c.uuid) {
                    tracing::debug!("Training Status: {:02x?}", note.value);
                }
            }
        }
    }

    let _ = peripheral.disconnect().await;
    state::set_connection(state, ConnectionState::Reconnecting);
}

async fn send_control(
    state: &SharedState,
    peripheral: &Peripheral,
    control: &Characteristic,
    cmd: ControlCommand,
) {
    match cmd.encode() {
        Ok(bytes) => match write_command_sequence(peripheral, control, &bytes).await {
            Ok(()) => state::push_event(state, format!("Control → {}", cmd.label())),
            Err(e) => state::push_event(state, format!("Control {} failed: {e:#}", cmd.label())),
        },
        Err(e) => state::set_error(state, format!("{e:#}")),
    }
}

/// Execute a control command over the ESLinker vendor protocol (FFF2).
async fn run_vendor_command(
    state: &SharedState,
    peripheral: &Peripheral,
    vendor_write: &Characteristic,
    cmd: ControlCommand,
    send_enabled: &mut bool,
    user_halted: &mut bool,
    last_keepalive: &mut Instant,
) {
    match cmd {
        ControlCommand::SetTargetSpeed(kmh) => {
            let (min, max) = speed_bounds(state);
            let kmh = kmh.clamp(min, max);
            let moving = state.lock().unwrap().data.speed_kmh() > 0.01;
            {
                let mut st = state.lock().unwrap();
                st.target_speed = kmh;
                st.target_user_set = true;
            }
            if moving || *send_enabled {
                *send_enabled = true;
                *user_halted = false;
                *last_keepalive = Instant::now() - Duration::from_secs(1);
                state::push_event(
                    state,
                    format!(
                        "Control → target speed {:.1} mph (vendor raw {})",
                        crate::units::kmh_to_mph(kmh),
                        vendor_speed_raw(kmh)
                    ),
                );
            } else {
                state::push_event(
                    state,
                    format!(
                        "Target speed {:.1} mph queued — press Start to apply",
                        crate::units::kmh_to_mph(kmh)
                    ),
                );
            }
        }
        ControlCommand::StartOrResume => {
            let (min, max) = speed_bounds(state);
            let target = state.lock().unwrap().target_speed.clamp(min, max);
            *user_halted = false;
            *send_enabled = true;
            *last_keepalive = Instant::now() - Duration::from_secs(1);
            {
                let mut st = state.lock().unwrap();
                st.target_speed = target;
                st.target_user_set = true;
            }
            state::push_event(
                state,
                format!(
                    "Control → start (vendor target {:.1} mph, raw {})",
                    crate::units::kmh_to_mph(target),
                    vendor_speed_raw(target)
                ),
            );
        }
        ControlCommand::Pause | ControlCommand::Stop => {
            *send_enabled = false;
            *user_halted = true;
            // A single zero-speed write can be missed/dropped by the pad; repeat a
            // few times so Stop reliably halts the belt.
            for _ in 0..3 {
                let _ = write_vendor(peripheral, vendor_write, &[0x01, 0x01, 0x00]).await;
                let _ = write_vendor(peripheral, vendor_write, &[0x04, 0x01, 0x00]).await;
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
            state::push_event(state, format!("Control → {} (vendor speed 0)", cmd.label()));
        }
        ControlCommand::RequestControl => {}
    }
}

/// Send one FTMS procedure the way the Besyfit app does: `REQUEST_CONTROL`
/// (`0x00`) first, a ~30 ms gap, then the actual opcode.
async fn write_command_sequence(
    peripheral: &Peripheral,
    control: &Characteristic,
    bytes: &[u8],
) -> Result<()> {
    if let Ok(rc) = ControlCommand::RequestControl.encode() {
        let _ = write_control(peripheral, control, &rc).await;
    }
    tokio::time::sleep(Duration::from_millis(30)).await;
    write_control(peripheral, control, bytes).await
}

fn write_type_for(c: &Characteristic) -> WriteType {
    if c.properties.contains(CharPropFlags::WRITE) {
        WriteType::WithResponse
    } else {
        WriteType::WithoutResponse
    }
}

async fn write_raw(peripheral: &Peripheral, characteristic: &Characteristic, bytes: &[u8]) -> Result<()> {
    peripheral
        .write(characteristic, bytes, write_type_for(characteristic))
        .await
        .with_context(|| format!("write to {}", characteristic.uuid))
}

/// Write to the ESLinker vendor command characteristic (FFF2), preferring
/// write-without-response like the Besyfit app.
async fn write_vendor(peripheral: &Peripheral, characteristic: &Characteristic, bytes: &[u8]) -> Result<()> {
    let write_type = if characteristic
        .properties
        .contains(CharPropFlags::WRITE_WITHOUT_RESPONSE)
    {
        WriteType::WithoutResponse
    } else {
        WriteType::WithResponse
    };
    peripheral
        .write(characteristic, bytes, write_type)
        .await
        .with_context(|| format!("vendor write to {}", characteristic.uuid))
}

/// Convert km/h to the vendor protocol's speed byte.
///
/// The pad travels in 0.1 mph steps (1 mph = 1.6 km/h in its firmware), so the
/// Besyfit app sends `round(kmh * 0.62137 * 10)`: 3.2 km/h -> 20 (2.0 mph).
fn vendor_speed_raw(kmh: f64) -> u8 {
    (crate::units::kmh_to_mph(kmh) * 10.0)
        .round()
        .clamp(0.0, 255.0) as u8
}

/// Build the Huawei/ESLinker FTMS unlock frame from the device name suffix.
///
/// The app takes the last 6 characters of e.g. `ESLinker-C5B365`, maps each
/// hex character to its 0..15 value and writes
/// `[0x01, 0x00, d0, d1, d2, d3, d4, d5]` to d18d2c10.
fn huawei_unlock_frame(name: &str) -> Option<[u8; 8]> {
    let suffix: Vec<char> = name.chars().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect();
    if suffix.len() != 6 {
        return None;
    }
    let mut frame = [0u8; 8];
    frame[0] = 0x01;
    frame[1] = 0x00;
    for (i, ch) in suffix.iter().enumerate() {
        frame[2 + i] = ch.to_digit(16)? as u8;
    }
    Some(frame)
}

async fn write_control(peripheral: &Peripheral, control: &Characteristic, bytes: &[u8]) -> Result<()> {
    peripheral
        .write(control, bytes, write_type_for(control))
        .await
        .context("control point write")
}

/// Effective speed bounds from the pad's advertised Supported Speed Range.
pub fn speed_bounds(state: &SharedState) -> (f64, f64) {
    let st = state.lock().unwrap();
    match &st.speed_range {
        Some(range) => (range.min_kmh.max(0.5), range.max_kmh.max(range.min_kmh.max(0.5))),
        None => (0.5, 4.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendor_speed_raw_maps_kmh_to_tenths_of_mph() {
        // Verified against the pad: 3.2 km/h = 2.0 mph -> raw 20 (2.0 * 10).
        assert_eq!(vendor_speed_raw(3.2), 20);
        assert_eq!(vendor_speed_raw(0.8), 5); // 0.5 mph minimum
        assert_eq!(vendor_speed_raw(6.4), 40); // 4.0 mph maximum
        assert_eq!(vendor_speed_raw(0.0), 0);
        assert_eq!(vendor_speed_raw(1000.0), 255);
    }

    #[test]
    fn huawei_unlock_frame_uses_last_six_hex_chars() {
        assert_eq!(
            huawei_unlock_frame("ESLinker-C5B365"),
            Some([0x01, 0x00, 0x0c, 0x05, 0x0b, 0x03, 0x06, 0x05])
        );
        assert_eq!(huawei_unlock_frame("ESLinker"), None);
        assert_eq!(huawei_unlock_frame("ESLinker-GGGGGG"), None);
    }
}

