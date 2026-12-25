//! Walking session history persisted as JSON Lines.
//!
//! Default location: `$XDG_DATA_HOME/walkingpad-dk38/sessions.jsonl`
//! (`~/.local/share/walkingpad-dk38/sessions.jsonl`). A session is recorded
//! from values observed while the tracker is connected, so restarting the
//! service mid-walk does not duplicate earlier segments.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Local, NaiveDate};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::state::{ConnectionState, PadState, SharedState};

const TICK: Duration = Duration::from_millis(500);
const OFFLINE_TICKS_BEFORE_END: u32 = 10;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub started_at: String,
    pub ended_at: String,
    pub elapsed_s: u32,
    pub distance_m: u32,
    pub energy_kcal: u32,
    pub avg_speed_kmh: f64,
    pub max_speed_kmh: f64,
}

#[derive(Debug, Clone)]
struct Active {
    started_at: DateTime<Local>,
    ended_at: DateTime<Local>,
    elapsed_s: u32,
    distance_m: u32,
    energy_kcal: u32,
    max_speed_kmh: f64,
    last_elapsed: u32,
    last_distance: u32,
    last_energy: u32,
}

impl Active {
    fn start(
        now: DateTime<Local>,
        last_elapsed: u32,
        last_distance: u32,
        last_energy: u32,
        speed_kmh: f64,
    ) -> Self {
        Self {
            started_at: now,
            ended_at: now,
            elapsed_s: 0,
            distance_m: 0,
            energy_kcal: 0,
            max_speed_kmh: speed_kmh.max(0.0),
            last_elapsed,
            last_distance,
            last_energy,
        }
    }

    fn update_from(
        &mut self,
        now: DateTime<Local>,
        elapsed: u32,
        distance: u32,
        energy: u32,
        speed_kmh: f64,
    ) {
        self.elapsed_s = self.elapsed_s.saturating_add(elapsed.saturating_sub(self.last_elapsed));
        self.distance_m = self.distance_m.saturating_add(distance.saturating_sub(self.last_distance));
        self.energy_kcal = self.energy_kcal.saturating_add(energy.saturating_sub(self.last_energy));
        self.last_elapsed = elapsed;
        self.last_distance = distance;
        self.last_energy = energy;
        if speed_kmh > self.max_speed_kmh {
            self.max_speed_kmh = speed_kmh;
        }
        self.ended_at = now;
    }

    fn finish(self, now: DateTime<Local>) -> SessionRecord {
        let avg_speed_kmh = if self.elapsed_s > 0 {
            (self.distance_m as f64 / 1000.0) / (self.elapsed_s as f64 / 3600.0)
        } else {
            0.0
        };
        SessionRecord {
            started_at: self.started_at.to_rfc3339(),
            ended_at: now.to_rfc3339(),
            elapsed_s: self.elapsed_s,
            distance_m: self.distance_m,
            energy_kcal: self.energy_kcal,
            avg_speed_kmh,
            max_speed_kmh: self.max_speed_kmh,
        }
    }
}

/// Tracks one observed walking session from state snapshots.
#[derive(Debug, Default)]
pub struct SessionTracker {
    active: Option<Active>,
    offline_ticks: u32,
}

impl SessionTracker {
    /// Feed one snapshot. Returns a finished session when the pad resets its
    /// counters or the connection stays down long enough.
    pub fn update(&mut self, snap: &PadState, now: DateTime<Local>) -> Option<SessionRecord> {
        if snap.connection == ConnectionState::Connected {
            self.offline_ticks = 0;
            let elapsed = snap.data.elapsed_s.unwrap_or(0) as u32;
            let distance = snap.data.total_distance_m.unwrap_or(0);
            let energy = snap.data.total_energy_kcal.unwrap_or(0) as u32;
            let speed = snap.data.speed_kmh();
            if let Some(active) = &mut self.active {
                let reset = elapsed.saturating_add(2) < active.last_elapsed
                    || distance.saturating_add(10) < active.last_distance
                    || energy.saturating_add(2) < active.last_energy;
                if reset {
                    let finished = self.active.take().map(|a| a.finish(now));
                    self.active = Some(Active::start(now, elapsed, distance, energy, speed));
                    return finished;
                }
                active.update_from(now, elapsed, distance, energy, speed);
                None
            } else if elapsed > 0 || distance > 0 || speed > 0.01 || energy > 0 {
                self.active = Some(Active::start(now, elapsed, distance, energy, speed));
                None
            } else {
                None
            }
        } else {
            self.offline_ticks = self.offline_ticks.saturating_add(1);
            if self.offline_ticks >= OFFLINE_TICKS_BEFORE_END {
                self.active.take().map(|a| a.finish(now))
            } else {
                None
            }
        }
    }

    /// Finish the active session immediately (process shutdown).
    pub fn finalize(&mut self, now: DateTime<Local>) -> Option<SessionRecord> {
        self.active.take().map(|a| a.finish(now))
    }

    /// Observed distance/elapsed of the in-progress session.
    pub fn active_totals(&self) -> (u32, u64) {
        self.active
            .as_ref()
            .map(|a| (a.distance_m, a.elapsed_s as u64))
            .unwrap_or((0, 0))
    }
}

fn should_keep(rec: &SessionRecord) -> bool {
    rec.elapsed_s > 0 || rec.distance_m > 0
}

pub fn default_history_path() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local").join("share"))
        })
        .unwrap_or_else(std::env::temp_dir);
    base.join("walkingpad-dk38").join("sessions.jsonl")
}

/// Append one session record as a JSON line.
pub fn append_record(path: &Path, rec: &SessionRecord) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    serde_json::to_writer(&mut file, rec).map_err(std::io::Error::other)?;
    file.write_all(b"\n")?;
    Ok(())
}

/// Sum completed sessions whose local end date is `day`.
pub fn load_today_totals(path: &Path, day: NaiveDate) -> (u32, u64) {
    let Ok(raw) = fs::read_to_string(path) else {
        return (0, 0);
    };
    let mut distance_m = 0u32;
    let mut elapsed_s = 0u64;
    for line in raw.lines() {
        let Ok(rec) = serde_json::from_str::<SessionRecord>(line) else {
            continue;
        };
        let Ok(ended) = DateTime::parse_from_rfc3339(&rec.ended_at) else {
            continue;
        };
        if ended.with_timezone(&Local).date_naive() == day {
            distance_m = distance_m.saturating_add(rec.distance_m);
            elapsed_s = elapsed_s.saturating_add(rec.elapsed_s as u64);
        }
    }
    (distance_m, elapsed_s)
}

pub struct HistoryHandle {
    stop: Option<oneshot::Sender<()>>,
    join: Option<JoinHandle<()>>,
}

impl HistoryHandle {
    /// Stop the recorder, flush the active session, and wait for the write.
    pub fn stop_and_flush(mut self, rt: &tokio::runtime::Runtime) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = rt.block_on(async {
                tokio::time::timeout(Duration::from_secs(3), join).await
            });
        }
    }
}

/// Spawn the session history recorder task on `rt`.
pub fn spawn(rt: &tokio::runtime::Runtime, state: SharedState) -> HistoryHandle {
    let (stop_tx, mut stop_rx) = oneshot::channel();
    let join = rt.spawn(async move {
        let path = default_history_path();
        let mut tracker = SessionTracker::default();
        let mut day = Local::now().date_naive();
        let (mut completed_distance, mut completed_elapsed) = load_today_totals(&path, day);
        let mut last_published: Option<(u32, u64)> = None;
        let mut tick = tokio::time::interval(TICK);

        loop {
            tokio::select! {
                _ = &mut stop_rx => {
                    let now = Local::now();
                    if let Some(rec) = tracker.finalize(now) {
                        if should_keep(&rec) {
                            if let Err(e) = append_record(&path, &rec) {
                                tracing::warn!("history write failed: {e}");
                            }
                        }
                    }
                    break;
                }
                _ = tick.tick() => {
                    let now = Local::now();
                    let today = now.date_naive();
                    if today != day {
                        day = today;
                        completed_distance = 0;
                        completed_elapsed = 0;
                    }
                    let snap = state.lock().unwrap().clone();
                    if let Some(rec) = tracker.update(&snap, now) {
                        if should_keep(&rec) {
                            if let Ok(ended) = DateTime::parse_from_rfc3339(&rec.ended_at) {
                                if ended.with_timezone(&Local).date_naive() == day {
                                    completed_distance =
                                        completed_distance.saturating_add(rec.distance_m);
                                    completed_elapsed =
                                        completed_elapsed.saturating_add(rec.elapsed_s as u64);
                                }
                            }
                            if let Err(e) = append_record(&path, &rec) {
                                tracing::warn!("history write failed: {e}");
                            }
                        }
                    }
                    let (active_distance, active_elapsed) = tracker.active_totals();
                    let totals = (
                        completed_distance.saturating_add(active_distance),
                        completed_elapsed.saturating_add(active_elapsed),
                    );
                    if last_published != Some(totals) {
                        let mut st = state.lock().unwrap();
                        st.today_distance_m = totals.0;
                        st.today_elapsed_s = totals.1;
                        last_published = Some(totals);
                    }
                }
            }
        }
    });
    HistoryHandle {
        stop: Some(stop_tx),
        join: Some(join),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ftms::TreadmillData;

    fn snap(conn: ConnectionState, elapsed: u16, distance: u32, energy: u16, speed: f64) -> PadState {
        PadState {
            connection: conn,
            data: TreadmillData {
                speed_kmh: Some(speed),
                total_distance_m: Some(distance),
                elapsed_s: Some(elapsed),
                total_energy_kcal: Some(energy),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn tracker_records_reset_and_disconnect() {
        let now = Local::now();
        let mut tracker = SessionTracker::default();

        // Joining mid-session only counts observed deltas.
        let s = snap(ConnectionState::Connected, 100, 500, 10, 3.0);
        assert!(tracker.update(&s, now).is_none());
        assert_eq!(tracker.active_totals(), (0, 0));

        let s = snap(ConnectionState::Connected, 110, 509, 11, 3.2);
        assert!(tracker.update(&s, now).is_none());
        assert_eq!(tracker.active_totals(), (9, 10));

        // Pad counter reset finalizes the observed session and starts fresh.
        let reset = snap(ConnectionState::Connected, 0, 0, 0, 0.0);
        let rec = tracker.update(&reset, now).expect("finished on reset");
        assert_eq!(rec.elapsed_s, 10);
        assert_eq!(rec.distance_m, 9);
        assert_eq!(rec.energy_kcal, 1);
        assert_eq!(rec.max_speed_kmh, 3.2);
        assert!((rec.avg_speed_kmh - 3.24).abs() < 1e-6);
        assert_eq!(tracker.active_totals(), (0, 0));

        // Walk briefly, then disconnect; session ends after the grace ticks.
        tracker.update(&snap(ConnectionState::Connected, 0, 0, 0, 0.0), now);
        tracker.update(&snap(ConnectionState::Connected, 5, 4, 0, 3.0), now);
        let offline = snap(ConnectionState::Disconnected, 5, 4, 0, 0.0);
        let mut finished = None;
        for _ in 0..OFFLINE_TICKS_BEFORE_END {
            finished = tracker.update(&offline, now);
            assert!(finished.is_none() || finished.as_ref().unwrap().elapsed_s == 5);
        }
        let rec = finished.expect("finished after offline grace");
        assert_eq!(rec.elapsed_s, 5);
        assert_eq!(rec.distance_m, 4);
    }

    #[test]
    fn append_and_today_totals_roundtrip() {
        let base = std::env::temp_dir().join(format!(
            "walkingpad-history-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let path = base.join("sessions.jsonl");
        let now = Local::now();
        let today = now.date_naive();
        let yesterday = now - chrono::Duration::days(1);
        let make = |ended: DateTime<Local>, distance_m: u32, elapsed_s: u32| SessionRecord {
            started_at: ended.to_rfc3339(),
            ended_at: ended.to_rfc3339(),
            elapsed_s,
            distance_m,
            energy_kcal: 1,
            avg_speed_kmh: 3.0,
            max_speed_kmh: 3.2,
        };
        append_record(&path, &make(yesterday, 700, 500)).unwrap();
        append_record(&path, &make(now, 120, 90)).unwrap();
        append_record(&path, &make(now, 30, 20)).unwrap();

        assert_eq!(load_today_totals(&path, today), (150, 110));
        assert_eq!(load_today_totals(&path, yesterday.date_naive()), (700, 500));
        let raw = fs::read_to_string(&path).unwrap();
        assert_eq!(raw.lines().count(), 3);
        let _ = fs::remove_dir_all(&base);
    }
}
