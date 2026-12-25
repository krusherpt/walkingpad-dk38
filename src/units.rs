//! Imperial display conversions.
//!
//! The pad's native interface (FTMS speed/range, vendor `0xE0` raw = mph × 10)
//! and this app's shared state stay in SI (`km/h`, meters). User-facing output
//! (GUI, tray, Discord, CLI, event log) is shown in imperial units.

pub const KM_PER_MILE: f64 = 1.609344;
pub const METERS_PER_MILE: f64 = 1609.344;
pub const MPH_PER_KMH: f64 = 1.0 / KM_PER_MILE;

pub fn kmh_to_mph(kmh: f64) -> f64 {
    kmh * MPH_PER_KMH
}

pub fn mph_to_kmh(mph: f64) -> f64 {
    mph * KM_PER_MILE
}

pub fn meters_to_miles(meters: f64) -> f64 {
    meters / METERS_PER_MILE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_speed_and_distance() {
        assert!((kmh_to_mph(3.2) - 1.9884).abs() < 1e-3);
        assert!((mph_to_kmh(2.0) - 3.2187).abs() < 1e-3);
        assert!((meters_to_miles(1609.344) - 1.0).abs() < 1e-9);
        let roundtrip = mph_to_kmh(kmh_to_mph(3.6));
        assert!((roundtrip - 3.6).abs() < 1e-9);
    }
}
