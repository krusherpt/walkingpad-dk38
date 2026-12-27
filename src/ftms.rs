//! Bluetooth SIG Fitness Machine Service (FTMS) encoding and decoding.
//!
//! Pure functions only — no BLE I/O — so every byte layout is unit-testable.
//! Layouts follow the SIG GATT Specification Supplement:
//! - Treadmill Data `0x2ACD`
//! - Fitness Machine Feature `0x2ACC`
//! - Supported Speed Range `0x2AD4`
//! - Fitness Machine Control Point `0x2AD9`
//! - Fitness Machine Status `0x2ADA`

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use crate::units;

pub const FLAG_MORE_DATA: u16 = 1 << 0;
pub const FLAG_AVERAGE_SPEED: u16 = 1 << 1;
pub const FLAG_TOTAL_DISTANCE: u16 = 1 << 2;
pub const FLAG_INCLINATION: u16 = 1 << 3;
pub const FLAG_ELEVATION_GAIN: u16 = 1 << 4;
pub const FLAG_INSTANTANEOUS_PACE: u16 = 1 << 5;
pub const FLAG_AVERAGE_PACE: u16 = 1 << 6;
pub const FLAG_EXPENDED_ENERGY: u16 = 1 << 7;
pub const FLAG_HEART_RATE: u16 = 1 << 8;
pub const FLAG_METABOLIC_EQUIVALENT: u16 = 1 << 9;
pub const FLAG_ELAPSED_TIME: u16 = 1 << 10;
pub const FLAG_REMAINING_TIME: u16 = 1 << 11;
pub const FLAG_FORCE_AND_POWER: u16 = 1 << 12;

/// One decoded Treadmill Data (`0x2ACD`) notification.
///
/// Every field is optional because the Flags bitfield decides what is present.
/// `Instantaneous Speed` is the odd one out: present when bit 0 is *clear*.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TreadmillData {
    pub flags: u16,
    pub speed_kmh: Option<f64>,
    pub avg_speed_kmh: Option<f64>,
    pub total_distance_m: Option<u32>,
    pub inclination_pct: Option<f64>,
    pub ramp_angle_deg: Option<f64>,
    pub positive_elevation_m: Option<f64>,
    pub negative_elevation_m: Option<f64>,
    pub instantaneous_pace_s_per_500m: Option<u16>,
    pub average_pace_s_per_500m: Option<u16>,
    pub total_energy_kcal: Option<u16>,
    pub energy_per_hour_kcal: Option<u16>,
    pub energy_per_minute_kcal: Option<u8>,
    pub heart_rate_bpm: Option<u8>,
    pub metabolic_equivalent: Option<f64>,
    pub elapsed_s: Option<u16>,
    pub remaining_s: Option<u16>,
    pub force_on_belt_n: Option<i16>,
    pub power_w: Option<i16>,
}

struct Reader<'a> {
    buf: &'a [u8],
    off: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, off: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.buf.len() < self.off + n {
            bail!(
                "truncated FTMS payload: need {} bytes at offset {}, have {}",
                n,
                self.off,
                self.buf.len()
            );
        }
        let s = &self.buf[self.off..self.off + n];
        self.off += n;
        Ok(s)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn i16(&mut self) -> Result<i16> {
        let b = self.take(2)?;
        Ok(i16::from_le_bytes([b[0], b[1]]))
    }

    fn u24(&mut self) -> Result<u32> {
        let b = self.take(3)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], 0]))
    }

    fn done(&self) -> bool {
        self.off == self.buf.len()
    }
}

impl TreadmillData {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut r = Reader::new(bytes);
        let flags = r.u16()?;
        let mut d = TreadmillData {
            flags,
            ..Default::default()
        };

        // Bit 0 = "More Data": Instantaneous Speed is present when bit 0 is 0.
        if flags & FLAG_MORE_DATA == 0 {
            d.speed_kmh = Some(r.u16()? as f64 / 100.0);
        }
        if flags & FLAG_AVERAGE_SPEED != 0 {
            d.avg_speed_kmh = Some(r.u16()? as f64 / 100.0);
        }
        if flags & FLAG_TOTAL_DISTANCE != 0 {
            d.total_distance_m = Some(r.u24()?);
        }
        if flags & FLAG_INCLINATION != 0 {
            d.inclination_pct = Some(r.i16()? as f64 / 10.0);
            d.ramp_angle_deg = Some(r.i16()? as f64 / 10.0);
        }
        if flags & FLAG_ELEVATION_GAIN != 0 {
            d.positive_elevation_m = Some(r.u16()? as f64 / 10.0);
            d.negative_elevation_m = Some(r.u16()? as f64 / 10.0);
        }
        if flags & FLAG_INSTANTANEOUS_PACE != 0 {
            d.instantaneous_pace_s_per_500m = Some(r.u16()?);
        }
        if flags & FLAG_AVERAGE_PACE != 0 {
            d.average_pace_s_per_500m = Some(r.u16()?);
        }
        if flags & FLAG_EXPENDED_ENERGY != 0 {
            d.total_energy_kcal = Some(r.u16()?);
            d.energy_per_hour_kcal = Some(r.u16()?);
            d.energy_per_minute_kcal = Some(r.u8()?);
        }
        if flags & FLAG_HEART_RATE != 0 {
            d.heart_rate_bpm = Some(r.u8()?);
        }
        if flags & FLAG_METABOLIC_EQUIVALENT != 0 {
            d.metabolic_equivalent = Some(r.u8()? as f64 / 10.0);
        }
        if flags & FLAG_ELAPSED_TIME != 0 {
            d.elapsed_s = Some(r.u16()?);
        }
        if flags & FLAG_REMAINING_TIME != 0 {
            d.remaining_s = Some(r.u16()?);
        }
        if flags & FLAG_FORCE_AND_POWER != 0 {
            d.force_on_belt_n = Some(r.i16()?);
            d.power_w = Some(r.i16()?);
        }

        if !r.done() {
            bail!(
                "FTMS Treadmill Data has {} trailing byte(s) (flags 0x{flags:04x})",
                bytes.len() - r.off
            );
        }
        Ok(d)
    }

    pub fn speed_kmh(&self) -> f64 {
        self.speed_kmh.unwrap_or(0.0)
    }

    pub fn distance_km(&self) -> f64 {
        self.total_distance_m.unwrap_or(0) as f64 / 1000.0
    }
}

impl TreadmillData {
    pub fn distance_miles(&self) -> f64 {
        units::meters_to_miles(self.total_distance_m.unwrap_or(0) as f64)
    }
}

/// Integrate distance/elapsed/energy from vendor `0xE0` speed frames.
///
/// Once the ESLinker vendor link is engaged the pad stops FTMS Treadmill Data,
/// so `distance`, `elapsed` and `energy` are accumulated locally from the
/// vendor speed (`speed_kmh`) over `dt_s` seconds. Energy uses a rough walking
/// estimate (~3.5 METs at 3 km/h).
pub fn apply_vendor_metrics(
    data: &mut TreadmillData,
    elapsed_s: &mut f64,
    distance_m: &mut f64,
    energy_kcal: &mut f64,
    speed_kmh: f64,
    dt_s: f64,
) {
    let dt = dt_s.clamp(0.0, 2.0);
    if speed_kmh > 0.01 && dt > 0.0 {
        *elapsed_s += dt;
        *distance_m += speed_kmh / 3600.0 * dt * 1000.0;
        *energy_kcal += speed_kmh * 0.018 * dt;
    }
    data.total_distance_m = Some(distance_m.floor().max(0.0).min(u32::MAX as f64) as u32);
    data.elapsed_s = Some(elapsed_s.floor().max(0.0).min(u16::MAX as f64) as u16);
    data.total_energy_kcal = Some(energy_kcal.floor().max(0.0).min(u16::MAX as f64) as u16);
}

/// Decoded Fitness Machine Feature (`0x2ACC`): machine features + target setting features.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineFeatures {
    pub machine: u32,
    pub target: u32,
}

impl MachineFeatures {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 8 {
            bail!("Fitness Machine Feature too short ({})", bytes.len());
        }
        Ok(Self {
            machine: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            target: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        })
    }

    pub fn supports_total_distance(&self) -> bool {
        self.machine & (1 << 2) != 0
    }

    pub fn supports_expended_energy(&self) -> bool {
        self.machine & (1 << 9) != 0
    }

    pub fn supports_elapsed_time(&self) -> bool {
        self.machine & (1 << 12) != 0
    }

    pub fn supports_speed_target_setting(&self) -> bool {
        self.target & (1 << 0) != 0
    }
}

/// Supported Speed Range (`0x2AD4`): min, max and increment, all 0.01 km/h units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpeedRange {
    pub min_kmh: f64,
    pub max_kmh: f64,
    pub increment_kmh: f64,
}

impl SpeedRange {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 6 {
            bail!("Supported Speed Range too short ({})", bytes.len());
        }
        let min = u16::from_le_bytes([bytes[0], bytes[1]]) as f64 / 100.0;
        let max = u16::from_le_bytes([bytes[2], bytes[3]]) as f64 / 100.0;
        let inc = u16::from_le_bytes([bytes[4], bytes[5]]) as f64 / 100.0;
        if max < min || max <= 0.0 {
            bail!("invalid speed range {min}..{max}");
        }
        Ok(Self {
            min_kmh: min,
            max_kmh: max,
            // Some pads report increment 0; treat it as 0.1 km/h for UI stepping.
            increment_kmh: if inc > 0.0 { inc } else { 0.1 },
        })
    }
}

/// Command written to the Fitness Machine Control Point (`0x2AD9`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ControlCommand {
    /// `0x00` — must be granted before any other command.
    RequestControl,
    /// `0x02` — set target speed (0.01 km/h resolution).
    SetTargetSpeed(f64),
    /// `0x07` — start or resume the belt.
    StartOrResume,
    /// `0x08 0x01` — stop (ends the session).
    Stop,
    /// `0x08 0x02` — pause (keeps the session).
    Pause,
}

impl ControlCommand {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let bytes = match *self {
            ControlCommand::RequestControl => vec![0x00],
            ControlCommand::SetTargetSpeed(kmh) => {
                if !kmh.is_finite() || kmh < 0.0 || kmh > 65.535 {
                    bail!("target speed out of range: {kmh}");
                }
                let raw = (kmh * 100.0).round() as u16;
                vec![0x02, (raw & 0xff) as u8, (raw >> 8) as u8]
            }
            ControlCommand::StartOrResume => vec![0x07],
            ControlCommand::Stop => vec![0x08, 0x01],
            ControlCommand::Pause => vec![0x08, 0x02],
        };
        Ok(bytes)
    }

    pub fn label(&self) -> String {
        match *self {
            ControlCommand::RequestControl => "request control".into(),
            ControlCommand::SetTargetSpeed(kmh) => {
                format!("set target speed {:.1} mph", units::kmh_to_mph(kmh))
            }
            ControlCommand::StartOrResume => "start/resume".into(),
            ControlCommand::Stop => "stop".into(),
            ControlCommand::Pause => "pause".into(),
        }
    }
}

/// Indication received from the Control Point: `0x80, request opcode, result code`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlResponse {
    pub request_opcode: u8,
    pub result_code: u8,
}

impl ControlResponse {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() >= 3 && bytes[0] == 0x80 {
            Some(Self {
                request_opcode: bytes[1],
                result_code: bytes[2],
            })
        } else {
            None
        }
    }

    pub fn is_success(&self) -> bool {
        self.result_code == 0x01
    }

    pub fn result_label(&self) -> &'static str {
        match self.result_code {
            0x01 => "success",
            0x02 => "op code not supported",
            0x03 => "invalid parameter",
            0x04 => "operation failed",
            0x05 => "control not permitted",
            0x06 => "unknown",
            _ => "unknown result",
        }
    }
}

/// Human-readable name of a Control Point request opcode.
pub fn control_opcode_name(op: u8) -> &'static str {
    match op {
        0x00 => "Request Control",
        0x01 => "Reset",
        0x02 => "Set Target Speed",
        0x03 => "Set Target Inclination",
        0x04 => "Set Target Resistance Level",
        0x05 => "Set Target Power",
        0x06 => "Set Target Heart Rate",
        0x07 => "Start or Resume",
        0x08 => "Stop or Pause",
        0x09 => "Set Targeted Expended Energy",
        0x0a => "Set Targeted Number of Steps",
        0x0b => "Set Targeted Number of Strides",
        0x0c => "Set Targeted Training Time",
        0x0d => "Set Targeted Time in 2 HR Zones",
        0x0e => "Set Targeted Time in 3 HR Zones",
        0x0f => "Set Targeted Time in 5 HR Zones",
        0x10 => "Set Indoor Bike Simulation Parameters",
        0x11 => "Set Wheel Circumference",
        0x12 => "Spin Down Control",
        0x13 => "Set Targeted Cadence",
        _ => "Unknown",
    }
}

/// Decode a Fitness Machine Status (`0x2ADA`) notification into a short description.
pub fn describe_machine_status(bytes: &[u8]) -> Option<String> {
    let op = *bytes.first()?;
    let text = match op {
        0x00 => "Reset".to_string(),
        0x01 => "Stopped or paused by the user".to_string(),
        0x02 => "Stopped by the server".to_string(),
        0x03 => "Started or resumed by the user".to_string(),
        0x04 => {
            if bytes.len() >= 3 {
                let kmh = u16::from_le_bytes([bytes[1], bytes[2]]) as f64 / 100.0;
                format!(
                    "Target speed changed to {:.1} mph",
                    units::kmh_to_mph(kmh)
                )
            } else {
                "Target speed changed".to_string()
            }
        }
        0x05 => "Target inclination changed".to_string(),
        0x06 => "Target resistance level changed".to_string(),
        0x07 => "Target power changed".to_string(),
        0x08 => "Target heart rate changed".to_string(),
        0x09 => "Targeted expended energy changed".to_string(),
        0x0a => "Targeted number of steps changed".to_string(),
        0x0b => "Targeted number of strides changed".to_string(),
        0x0c => "Targeted training time changed".to_string(),
        0x0d => "Targeted time in 2 HR zones changed".to_string(),
        0x0e => "Targeted time in 3 HR zones changed".to_string(),
        0x0f => "Targeted time in 5 HR zones changed".to_string(),
        0x10 => "Indoor bike simulation parameters changed".to_string(),
        0x11 => "Wheel circumference changed".to_string(),
        0x12 => "Spin down status".to_string(),
        0x13 => "Targeted cadence changed".to_string(),
        0xff => "Control permission lost".to_string(),
        other => format!("Status 0x{other:02x}"),
    };
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_lichico_dk38_notification() {
        // Captured live from ESLinker-C5B365 (Lichico DK-38AB-2) at 3.2 km/h.
        let raw = [
            0x84, 0x04, 0x40, 0x01, 0x7f, 0x02, 0x00, 0x2b, 0x00, 0x00, 0x00, 0x00, 0x39, 0x03,
        ];
        let d = TreadmillData::parse(&raw).unwrap();
        assert_eq!(d.flags, 0x0484);
        assert_eq!(d.speed_kmh, Some(3.20));
        assert_eq!(d.total_distance_m, Some(639));
        assert_eq!(d.total_energy_kcal, Some(43));
        assert_eq!(d.elapsed_s, Some(825));
        assert_eq!(d.avg_speed_kmh, None);
        assert_eq!(d.heart_rate_bpm, None);
    }

    #[test]
    fn decodes_minimal_payload_with_only_instant_speed() {
        // Flags 0x0000: bit0 clear -> instantaneous speed present, nothing else.
        let raw = [0x00, 0x00, 0x2c, 0x01];
        let d = TreadmillData::parse(&raw).unwrap();
        assert_eq!(d.speed_kmh, Some(3.0));
        assert_eq!(d.avg_speed_kmh, None);
        assert_eq!(d.total_distance_m, None);
    }

    #[test]
    fn decodes_full_payload() {
        // flags: bits 1..12 set, bit 0 clear -> every field is present.
        let flags: u16 = 0x1ffe;
        let mut raw = flags.to_le_bytes().to_vec();
        raw.extend_from_slice(&275u16.to_le_bytes()); // instant speed 2.75 km/h
        raw.extend_from_slice(&250u16.to_le_bytes()); // avg speed 2.50 km/h
        raw.extend_from_slice(&123_456u32.to_le_bytes()[..3]); // distance 123456 m
        raw.extend_from_slice(&15i16.to_le_bytes()); // incl 1.5 %
        raw.extend_from_slice(&(-20i16).to_le_bytes()); // ramp -2.0 deg
        raw.extend_from_slice(&105u16.to_le_bytes()); // +10.5 m
        raw.extend_from_slice(&35u16.to_le_bytes()); // -3.5 m
        raw.extend_from_slice(&200u16.to_le_bytes()); // inst pace 200 s
        raw.extend_from_slice(&210u16.to_le_bytes()); // avg pace
        raw.extend_from_slice(&321u16.to_le_bytes()); // energy 321 kcal
        raw.extend_from_slice(&400u16.to_le_bytes()); // per hour
        raw.push(7); // per minute
        raw.push(142); // heart rate
        raw.push(85); // MET 8.5
        raw.extend_from_slice(&3600u16.to_le_bytes()); // elapsed
        raw.extend_from_slice(&120u16.to_le_bytes()); // remaining
        raw.extend_from_slice(&(-12i16).to_le_bytes()); // force
        raw.extend_from_slice(&180i16.to_le_bytes()); // power
        let d = TreadmillData::parse(&raw).unwrap();
        assert_eq!(d.speed_kmh, Some(2.75));
        assert_eq!(d.avg_speed_kmh, Some(2.5));
        assert_eq!(d.total_distance_m, Some(123_456));
        assert_eq!(d.inclination_pct, Some(1.5));
        assert_eq!(d.ramp_angle_deg, Some(-2.0));
        assert_eq!(d.positive_elevation_m, Some(10.5));
        assert_eq!(d.negative_elevation_m, Some(3.5));
        assert_eq!(d.instantaneous_pace_s_per_500m, Some(200));
        assert_eq!(d.average_pace_s_per_500m, Some(210));
        assert_eq!(d.total_energy_kcal, Some(321));
        assert_eq!(d.energy_per_hour_kcal, Some(400));
        assert_eq!(d.energy_per_minute_kcal, Some(7));
        assert_eq!(d.heart_rate_bpm, Some(142));
        assert_eq!(d.metabolic_equivalent, Some(8.5));
        assert_eq!(d.elapsed_s, Some(3600));
        assert_eq!(d.remaining_s, Some(120));
        assert_eq!(d.force_on_belt_n, Some(-12));
        assert_eq!(d.power_w, Some(180));
    }

    #[test]
    fn rejects_truncated_payload() {
        let raw = [0x84, 0x04, 0x40, 0x01, 0x7f];
        assert!(TreadmillData::parse(&raw).is_err());
    }

    #[test]
    fn rejects_trailing_garbage() {
        let raw = [
            0x84, 0x04, 0x40, 0x01, 0x7f, 0x02, 0x00, 0x2b, 0x00, 0x00, 0x00, 0x00, 0x39, 0x03,
            0xaa,
        ];
        assert!(TreadmillData::parse(&raw).is_err());
    }

    #[test]
    fn encodes_control_commands() {
        assert_eq!(ControlCommand::RequestControl.encode().unwrap(), [0x00]);
        assert_eq!(ControlCommand::StartOrResume.encode().unwrap(), [0x07]);
        assert_eq!(ControlCommand::Stop.encode().unwrap(), [0x08, 0x01]);
        assert_eq!(ControlCommand::Pause.encode().unwrap(), [0x08, 0x02]);
        assert_eq!(
            ControlCommand::SetTargetSpeed(2.5).encode().unwrap(),
            [0x02, 0xfa, 0x00]
        );
        assert_eq!(
            ControlCommand::SetTargetSpeed(4.0).encode().unwrap(),
            [0x02, 0x90, 0x01]
        );
        assert!(ControlCommand::SetTargetSpeed(-1.0).encode().is_err());
        assert!(ControlCommand::SetTargetSpeed(100.0).encode().is_err());
    }

    #[test]
    fn parses_control_response() {
        let r = ControlResponse::parse(&[0x80, 0x02, 0x01]).unwrap();
        assert_eq!(r.request_opcode, 0x02);
        assert_eq!(r.result_code, 0x01);
        assert!(r.is_success());
        assert_eq!(ControlResponse::parse(&[0x80, 0x00, 0x04]).unwrap().result_label(), "operation failed");
        assert!(ControlResponse::parse(&[0x01, 0x02, 0x03]).is_none());
    }

    #[test]
    fn parses_speed_range_as_reported_by_pad() {
        // ESLinker-C5B365 reports 0.5 .. 4.0 km/h with a zero increment.
        let r = SpeedRange::parse(&[0x32, 0x00, 0x90, 0x01, 0x00, 0x00]).unwrap();
        assert_eq!(r.min_kmh, 0.5);
        assert_eq!(r.max_kmh, 4.0);
        assert_eq!(r.increment_kmh, 0.1);
    }

    #[test]
    fn parses_features() {
        // Captured from ESLinker-C5B365.
        let f = MachineFeatures::parse(&[0x04, 0x12, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00]).unwrap();
        assert_eq!(f.machine, 0x1204);
        assert_eq!(f.target, 1);
        assert!(f.supports_total_distance());
        assert!(f.supports_expended_energy());
        assert!(f.supports_elapsed_time());
        assert!(f.supports_speed_target_setting());
    }

    #[test]
    fn integrates_vendor_speed_metrics() {
        let mut data = TreadmillData::default();
        let (mut elapsed, mut distance, mut energy) = (0.0, 0.0, 0.0);
        for _ in 0..30 {
            apply_vendor_metrics(&mut data, &mut elapsed, &mut distance, &mut energy, 3.2, 1.0);
        }
        // 3.2 km/h for 30 s = 26.67 m and ~1.7 kcal.
        assert_eq!(data.elapsed_s, Some(30));
        assert_eq!(data.total_distance_m, Some(26));
        assert_eq!(data.total_energy_kcal, Some(1));
        assert!((data.distance_km() - 0.026).abs() < 1e-6);

        // Zero speed does not accumulate; huge gaps are clamped to 2 s.
        let before = (elapsed, distance, energy);
        apply_vendor_metrics(&mut data, &mut elapsed, &mut distance, &mut energy, 0.0, 1.0);
        assert_eq!((elapsed, distance, energy), before);
        apply_vendor_metrics(&mut data, &mut elapsed, &mut distance, &mut energy, 3.2, 60.0);
        assert!((elapsed - 32.0).abs() < 1e-9);
        assert!((distance - (26.0 + 3.2 / 3600.0 * 2.0 * 1000.0)).abs() < 0.8);
    }

    #[test]
    fn describes_target_speed_status() {
        let s = describe_machine_status(&[0x04, 0x90, 0x01]).unwrap();
        assert_eq!(s, "Target speed changed to 2.5 mph");
        assert_eq!(describe_machine_status(&[0xff]).unwrap(), "Control permission lost");
    }
}
