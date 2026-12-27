//! Walking session history persisted as JSON Lines.
//!
//! Default locations under `$XDG_DATA_HOME/walkingpad-dk38/`
//! (`~/.local/share/walkingpad-dk38/`):
//! - `sessions.jsonl` — completed sessions, one JSON object per line;
//! - `active.json` — the in-progress session, persisted across tracker restarts.
//!
//! The pad's FTMS counters (`elapsed_s`, distance, energy) are cumulative for
//! the current belt session. Joining mid-session records the full counters, and
//! `active.json` lets a restarted tracker resume the same session without
//! losing the earlier part or appending a duplicate. A session is finalized
//! once when the pad resets its counters or the BLE link stays disconnected.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, NaiveDate};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::state::{ConnectionState, PadState, SharedState};

const TICK: Duration = Duration::from_millis(500);
const OFFLINE_TICKS_BEFORE_END: u32 = 10;
const ACTIVE_SAVE_INTERVAL: Duration = Duration::from_secs(5);

fn default_activity() -> String {
    "walking".to_string()
}

fn default_profile_id() -> String {
    "default".to_string()
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionRecord {
    #[serde(default)]
    pub id: String,
    #[serde(default = "default_profile_id")]
    pub profile_id: String,
    #[serde(default = "default_activity")]
    pub activity: String,
    pub started_at: String,
    pub ended_at: String,
    pub elapsed_s: u32,
    pub distance_m: u32,
    pub energy_kcal: u32,
    pub avg_speed_kmh: f64,
    pub max_speed_kmh: f64,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ActiveFile {
    #[serde(default = "default_profile_id")]
    profile_id: String,
    #[serde(default = "default_activity")]
    activity: String,
    started_at: String,
    ended_at: String,
    elapsed_s: u32,
    distance_m: u32,
    energy_kcal: u32,
    max_speed_kmh: f64,
    last_elapsed: u32,
    last_distance: u32,
    last_energy: u32,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Debug, Clone)]
struct Active {
    profile_id: String,
    activity: String,
    started_at: DateTime<Local>,
    ended_at: DateTime<Local>,
    elapsed_s: u32,
    distance_m: u32,
    energy_kcal: u32,
    max_speed_kmh: f64,
    last_elapsed: u32,
    last_distance: u32,
    last_energy: u32,
    notes: String,
    tags: Vec<String>,
}

impl Active {
    /// Start tracking a pad session whose counters are already at `elapsed`,
    /// `distance`, `energy` (cumulative for this belt session).
    fn start(
        now: DateTime<Local>,
        elapsed: u32,
        distance: u32,
        energy: u32,
        speed_kmh: f64,
        profile_id: String,
    ) -> Self {
        let started_at = now - chrono::Duration::seconds(elapsed as i64);
        Self {
            profile_id: if profile_id.is_empty() {
                default_profile_id()
            } else {
                profile_id
            },
            activity: default_activity(),
            started_at,
            ended_at: now,
            elapsed_s: elapsed,
            distance_m: distance,
            energy_kcal: energy,
            max_speed_kmh: speed_kmh.max(0.0),
            last_elapsed: elapsed,
            last_distance: distance,
            last_energy: energy,
            notes: String::new(),
            tags: Vec::new(),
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
        self.elapsed_s = self
            .elapsed_s
            .saturating_add(elapsed.saturating_sub(self.last_elapsed));
        self.distance_m = self
            .distance_m
            .saturating_add(distance.saturating_sub(self.last_distance));
        self.energy_kcal = self
            .energy_kcal
            .saturating_add(energy.saturating_sub(self.last_energy));
        self.last_elapsed = elapsed;
        self.last_distance = distance;
        self.last_energy = energy;
        if speed_kmh > self.max_speed_kmh {
            self.max_speed_kmh = speed_kmh;
        }
        self.ended_at = now;
    }

    fn finish(self) -> SessionRecord {
        let avg_speed_kmh = if self.elapsed_s > 0 {
            (self.distance_m as f64 / 1000.0) / (self.elapsed_s as f64 / 3600.0)
        } else {
            0.0
        };
        SessionRecord {
            id: format!("wp-{}", self.started_at.timestamp_millis()),
            profile_id: self.profile_id.clone(),
            activity: self.activity.clone(),
            started_at: self.started_at.to_rfc3339(),
            // Use the last observation time, not the detection time, so a
            // session resumed on a later day is attributed to the day it ran.
            ended_at: self.ended_at.to_rfc3339(),
            elapsed_s: self.elapsed_s,
            distance_m: self.distance_m,
            energy_kcal: self.energy_kcal,
            avg_speed_kmh,
            max_speed_kmh: self.max_speed_kmh,
            notes: self.notes.clone(),
            tags: self.tags.clone(),
        }
    }

    fn to_file(&self) -> ActiveFile {
        ActiveFile {
            profile_id: self.profile_id.clone(),
            activity: self.activity.clone(),
            started_at: self.started_at.to_rfc3339(),
            ended_at: self.ended_at.to_rfc3339(),
            elapsed_s: self.elapsed_s,
            distance_m: self.distance_m,
            energy_kcal: self.energy_kcal,
            max_speed_kmh: self.max_speed_kmh,
            last_elapsed: self.last_elapsed,
            last_distance: self.last_distance,
            last_energy: self.last_energy,
            notes: self.notes.clone(),
            tags: self.tags.clone(),
        }
    }

    fn from_file(file: ActiveFile) -> Option<Self> {
        let started_at = DateTime::parse_from_rfc3339(&file.started_at)
            .ok()?
            .with_timezone(&Local);
        let ended_at = DateTime::parse_from_rfc3339(&file.ended_at)
            .ok()?
            .with_timezone(&Local);
        Some(Self {
            profile_id: if file.profile_id.is_empty() {
                default_profile_id()
            } else {
                file.profile_id
            },
            activity: if file.activity.is_empty() {
                default_activity()
            } else {
                file.activity
            },
            started_at,
            ended_at,
            elapsed_s: file.elapsed_s,
            distance_m: file.distance_m,
            energy_kcal: file.energy_kcal,
            max_speed_kmh: file.max_speed_kmh,
            last_elapsed: file.last_elapsed,
            last_distance: file.last_distance,
            last_energy: file.last_energy,
            notes: file.notes,
            tags: file.tags,
        })
    }
}

/// Tracks the active walking session from state snapshots.
#[derive(Debug, Default)]
pub struct SessionTracker {
    active: Option<Active>,
    offline_ticks: u32,
    seen_connected: bool,
}

impl SessionTracker {
    /// Resume from a previously persisted active session (if any).
    fn with_active(active: Option<Active>) -> Self {
        Self {
            active,
            offline_ticks: 0,
            seen_connected: false,
        }
    }

    /// Feed one snapshot. Returns a finished session when the pad resets its
    /// counters or the connection stays down long enough after being connected.
    pub fn update(&mut self, snap: &PadState, now: DateTime<Local>) -> Option<SessionRecord> {
        if snap.connection == ConnectionState::Connected {
            // A freshly connected link reports no FTMS telemetry for a moment;
            // do not mistake that for the pad resetting its session counters.
            let has_telemetry = snap.data.speed_kmh.is_some()
                || snap.data.total_distance_m.is_some()
                || snap.data.elapsed_s.is_some()
                || snap.data.total_energy_kcal.is_some();
            if !has_telemetry {
                self.offline_ticks = 0;
                return None;
            }
            self.seen_connected = true;
            self.offline_ticks = 0;
            let elapsed = snap.data.elapsed_s.unwrap_or(0) as u32;
            let distance = snap.data.total_distance_m.unwrap_or(0);
            let energy = snap.data.total_energy_kcal.unwrap_or(0) as u32;
            let speed = snap.data.speed_kmh();
            if let Some(active) = &mut self.active {
                // Counters are cumulative for one belt session and only ever
                // decrease when the pad starts a new session (including the
                // vendor handshake reset), so any decrease is a reset.
                let reset = elapsed < active.last_elapsed
                    || distance < active.last_distance
                    || energy < active.last_energy;
                if reset {
                    let finished = self.active.take().map(|a| a.finish());
                    if has_activity(elapsed, distance, energy, speed) {
                        self.active = Some(Active::start(
                            now,
                            elapsed,
                            distance,
                            energy,
                            speed,
                            snap.active_profile_id.clone(),
                        ));
                    }
                    return finished;
                }
                active.update_from(now, elapsed, distance, energy, speed);
                None
            } else if has_activity(elapsed, distance, energy, speed) {
                self.active = Some(Active::start(
                    now,
                    elapsed,
                    distance,
                    energy,
                    speed,
                    snap.active_profile_id.clone(),
                ));
                None
            } else {
                None
            }
        } else if self.seen_connected {
            self.offline_ticks = self.offline_ticks.saturating_add(1);
            if self.offline_ticks >= OFFLINE_TICKS_BEFORE_END {
                self.active.take().map(|a| a.finish())
            } else {
                None
            }
        } else {
            // A session loaded from active.json must wait for a connection
            // before the offline grace period can end it.
            None
        }
    }

    pub fn has_active(&self) -> bool {
        self.active.is_some()
    }

    /// Distance/elapsed of the in-progress session regardless of date.
    #[cfg(test)]
    fn active_totals(&self) -> (u32, u64) {
        self.active
            .as_ref()
            .map(|a| (a.distance_m, a.elapsed_s as u64))
            .unwrap_or((0, 0))
    }

    /// Distance/elapsed of the in-progress session attributed to local `day`.
    pub fn active_totals_for(&self, day: NaiveDate) -> (u32, u64) {
        match &self.active {
            Some(a) if a.ended_at.date_naive() == day => (a.distance_m, a.elapsed_s as u64),
            _ => (0, 0),
        }
    }

    /// Persist the active session atomically, or remove the file when idle.
    pub fn save_active(&self, path: &Path) -> std::io::Result<()> {
        match &self.active {
            Some(active) => {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let tmp = path.with_extension("json.tmp");
                let mut file = fs::File::create(&tmp)?;
                serde_json::to_writer(&mut file, &active.to_file())
                    .map_err(std::io::Error::other)?;
                file.write_all(b"\n")?;
                fs::rename(&tmp, path)?;
                Ok(())
            }
            None => match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
            },
        }
    }
}

fn has_activity(elapsed: u32, distance: u32, energy: u32, speed_kmh: f64) -> bool {
    elapsed > 0 || distance > 0 || energy > 0 || speed_kmh > 0.01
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

pub fn active_session_path(history_path: &Path) -> PathBuf {
    history_path.with_file_name("active.json")
}

fn load_active(path: &Path) -> Option<Active> {
    let raw = fs::read_to_string(path).ok()?;
    let file: ActiveFile = serde_json::from_str(&raw).ok()?;
    Active::from_file(file)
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

fn parse_rfc3339(value: &str) -> Option<DateTime<Local>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.with_timezone(&Local))
}

fn starts_close(a: &str, b: &str) -> bool {
    match (parse_rfc3339(a), parse_rfc3339(b)) {
        (Some(a), Some(b)) => (a - b).num_milliseconds().abs() <= 5000,
        _ => false,
    }
}

fn records_same_session(existing: &SessionRecord, rec: &SessionRecord) -> bool {
    if !starts_close(&existing.started_at, &rec.started_at) {
        return false;
    }
    if let (Some(old_end), Some(new_end)) = (
        parse_rfc3339(&existing.ended_at),
        parse_rfc3339(&rec.ended_at),
    ) {
        if old_end > new_end {
            return false;
        }
    }
    rec.elapsed_s >= existing.elapsed_s || rec.distance_m >= existing.distance_m
}

/// Outcome of [`upsert_record`].
#[derive(Debug, Clone, PartialEq)]
pub struct UpsertOutcome {
    /// Previous partial record replaced by this session, if any.
    pub replaced: Option<SessionRecord>,
}

fn rewrite_records(path: &Path, lines: &[String]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("jsonl.tmp");
    let mut file = fs::File::create(&tmp)?;
    for line in lines {
        writeln!(file, "{line}")?;
    }
    fs::rename(&tmp, path)
}

/// Append `rec`, or replace an earlier partial record for the same pad session
/// (matching start time within 5 s and no longer than the new record).
///
/// This keeps a walk recorded exactly once when an older tracker version left a
/// partial session in `sessions.jsonl` before active-session persistence.
pub fn upsert_record(path: &Path, rec: &SessionRecord) -> std::io::Result<UpsertOutcome> {
    let Ok(raw) = fs::read_to_string(path) else {
        append_record(path, rec)?;
        return Ok(UpsertOutcome { replaced: None });
    };
    let mut replaced = None;
    let mut matched = false;
    let mut lines = Vec::new();
    for line in raw.lines() {
        if !matched {
            if let Ok(existing) = serde_json::from_str::<SessionRecord>(line) {
                if records_same_session(&existing, rec) {
                    replaced = Some(existing);
                    lines.push(serde_json::to_string(rec).map_err(std::io::Error::other)?);
                    matched = true;
                    continue;
                }
            }
        }
        lines.push(line.to_string());
    }
    if !matched {
        append_record(path, rec)?;
        return Ok(UpsertOutcome { replaced: None });
    }
    rewrite_records(path, &lines)?;
    Ok(UpsertOutcome { replaced })
}

/// Remove a completed record whose start matches `started_at` (migration for a
/// partial record left by an older version while `active.json` holds the
/// resumed full session).
fn remove_matching_record(
    path: &Path,
    started_at: &str,
) -> std::io::Result<Option<SessionRecord>> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut removed = None;
    let mut lines = Vec::new();
    for line in raw.lines() {
        if removed.is_none() {
            if let Ok(existing) = serde_json::from_str::<SessionRecord>(line) {
                if starts_close(&existing.started_at, started_at) {
                    removed = Some(existing);
                    continue;
                }
            }
        }
        lines.push(line.to_string());
    }
    if removed.is_some() {
        rewrite_records(path, &lines)?;
    }
    Ok(removed)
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

/// Stable id for a session record (derives from `started_at` for old records).
pub fn record_id(rec: &SessionRecord) -> String {
    if !rec.id.is_empty() {
        return rec.id.clone();
    }
    match parse_rfc3339(&rec.started_at) {
        Some(started) => format!("wp-{}", started.timestamp_millis()),
        None => format!("wp-{}", rec.started_at),
    }
}

/// Load all completed sessions, filling defaults for records written by older
/// versions (id, profile id, activity type).
pub fn load_sessions(path: &Path) -> Vec<SessionRecord> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut sessions = Vec::new();
    for line in raw.lines() {
        let Ok(mut rec) = serde_json::from_str::<SessionRecord>(line) else {
            continue;
        };
        rec.id = record_id(&rec);
        if rec.profile_id.trim().is_empty() {
            rec.profile_id = default_profile_id();
        }
        if rec.activity.trim().is_empty() {
            rec.activity = default_activity();
        }
        sessions.push(rec);
    }
    sessions
}

/// Edit the activity type and notes of one completed session.
pub fn update_session_meta(
    path: &Path,
    id: &str,
    activity: &str,
    notes: &str,
) -> std::io::Result<bool> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let activity = if activity.trim().is_empty() {
        default_activity()
    } else {
        activity.trim().to_string()
    };
    let mut updated = false;
    let mut lines = Vec::new();
    for line in raw.lines() {
        if let Ok(mut rec) = serde_json::from_str::<SessionRecord>(line) {
            if record_id(&rec) == id || rec.started_at == id {
                rec.id = record_id(&rec);
                rec.profile_id = if rec.profile_id.trim().is_empty() {
                    default_profile_id()
                } else {
                    rec.profile_id.clone()
                };
                rec.activity = activity.clone();
                rec.notes = notes.to_string();
                lines.push(serde_json::to_string(&rec).map_err(std::io::Error::other)?);
                updated = true;
                continue;
            }
        }
        lines.push(line.to_string());
    }
    if updated {
        rewrite_records(path, &lines)?;
    }
    Ok(updated)
}

pub struct HistoryHandle {
    stop: Option<oneshot::Sender<()>>,
    join: Option<JoinHandle<()>>,
}

impl HistoryHandle {
    /// Stop the recorder, persist the active session, and wait for the write.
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
        let active_path = active_session_path(&path);
        let active = load_active(&active_path);
        if let Some(a) = &active {
            match remove_matching_record(&path, &a.started_at.to_rfc3339()) {
                Ok(Some(old)) => tracing::info!(
                    "merged previous partial session ({} s, {} m) into active session",
                    old.elapsed_s,
                    old.distance_m
                ),
                Ok(None) => {}
                Err(e) => tracing::warn!("history migration failed: {e}"),
            }
        }
        let mut tracker = SessionTracker::with_active(active);
        let mut day = Local::now().date_naive();
        let (mut completed_distance, mut completed_elapsed) = load_today_totals(&path, day);
        let mut last_active_save = Instant::now() - ACTIVE_SAVE_INTERVAL;
        let mut tick = tokio::time::interval(TICK);

        // Publish persisted totals immediately on startup.
        let (active_distance, active_elapsed) = tracker.active_totals_for(day);
        let totals = (
            completed_distance.saturating_add(active_distance),
            completed_elapsed.saturating_add(active_elapsed),
        );
        {
            let mut st = state.lock().unwrap();
            st.today_distance_m = totals.0;
            st.today_elapsed_s = totals.1;
        }
        let mut last_published: Option<(u32, u64)> = Some(totals);

        loop {
            tokio::select! {
                _ = &mut stop_rx => {
                    if let Err(e) = tracker.save_active(&active_path) {
                        tracing::warn!("active session write failed: {e}");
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
                            let ended_today = parse_rfc3339(&rec.ended_at)
                                .map(|ended| ended.date_naive() == day)
                                .unwrap_or(false);
                            match upsert_record(&path, &rec) {
                                Ok(outcome) => {
                                    if let Some(old) = outcome.replaced {
                                        if let Some(ended) = parse_rfc3339(&old.ended_at) {
                                            if ended.date_naive() == day {
                                                completed_distance = completed_distance
                                                    .saturating_sub(old.distance_m);
                                                completed_elapsed = completed_elapsed
                                                    .saturating_sub(old.elapsed_s as u64);
                                            }
                                        }
                                    }
                                    if ended_today {
                                        completed_distance =
                                            completed_distance.saturating_add(rec.distance_m);
                                        completed_elapsed = completed_elapsed
                                            .saturating_add(rec.elapsed_s as u64);
                                    }
                                }
                                Err(e) => tracing::warn!("history write failed: {e}"),
                            }
                        }
                        if let Err(e) = tracker.save_active(&active_path) {
                            tracing::warn!("active session write failed: {e}");
                        }
                        last_active_save = Instant::now();
                    } else if tracker.has_active()
                        && last_active_save.elapsed() >= ACTIVE_SAVE_INTERVAL
                    {
                        if let Err(e) = tracker.save_active(&active_path) {
                            tracing::warn!("active session write failed: {e}");
                        }
                        last_active_save = Instant::now();
                    }
                    let (active_distance, active_elapsed) = tracker.active_totals_for(day);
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

    fn temp_base(tag: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "walkingpad-history-{tag}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        base
    }

    #[test]
    fn tracker_records_full_session_and_reset() {
        let now = Local::now();
        let mut tracker = SessionTracker::default();

        // Joining mid-session records the full pad counters, not just deltas.
        let mut s = snap(ConnectionState::Connected, 100, 90, 3, 3.0);
        s.active_profile_id = "alice".to_string();
        assert!(tracker.update(&s, now).is_none());
        assert_eq!(tracker.active_totals(), (90, 100));

        let s = snap(ConnectionState::Connected, 110, 99, 4, 3.2);
        assert!(tracker.update(&s, now).is_none());
        assert_eq!(tracker.active_totals(), (99, 110));

        // Connected before the first FTMS notification: keep the session.
        let no_data = PadState {
            connection: ConnectionState::Connected,
            ..Default::default()
        };
        assert!(tracker.update(&no_data, now).is_none());
        assert_eq!(tracker.active_totals(), (99, 110));

        // Pad counter reset finalizes the full session once.
        let reset = snap(ConnectionState::Connected, 0, 0, 0, 0.0);
        let rec = tracker.update(&reset, now).expect("finished on reset");
        assert_eq!(rec.elapsed_s, 110);
        assert_eq!(rec.distance_m, 99);
        assert_eq!(rec.energy_kcal, 4);
        assert_eq!(rec.max_speed_kmh, 3.2);
        assert!((rec.avg_speed_kmh - 3.24).abs() < 1e-6);
        assert_eq!(rec.profile_id, "alice");
        assert!(rec.id.starts_with("wp-"));
        assert_eq!(rec.activity, "walking");
        assert_eq!(tracker.active_totals(), (0, 0));

        // Walk briefly, then disconnect; session ends after the grace ticks.
        tracker.update(&snap(ConnectionState::Connected, 0, 0, 0, 0.0), now);
        tracker.update(&snap(ConnectionState::Connected, 5, 4, 0, 3.0), now);
        assert_eq!(tracker.active_totals(), (4, 5));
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
    fn persists_active_across_restart_without_duplicates() {
        let base = temp_base("restart");
        let history_path = base.join("sessions.jsonl");
        let active_path = active_session_path(&history_path);
        let now = Local::now();

        let mut first = SessionTracker::default();
        first.update(&snap(ConnectionState::Connected, 10, 9, 1, 3.0), now);
        assert_eq!(first.active_totals(), (9, 10));
        first.save_active(&active_path).unwrap();
        let loaded = load_active(&active_path).expect("active session persisted");
        assert_eq!((loaded.distance_m, loaded.elapsed_s), (9, 10));

        let mut second = SessionTracker::with_active(Some(loaded));
        // A persisted session is not finalized while a fresh connection has
        // not delivered FTMS telemetry yet.
        let no_data = PadState {
            connection: ConnectionState::Connected,
            ..Default::default()
        };
        assert!(second.update(&no_data, now).is_none());
        assert_eq!(second.active_totals(), (9, 10));
        // Nor just because the pad is not connected yet (scanning at startup).
        let offline = snap(ConnectionState::Disconnected, 10, 9, 1, 0.0);
        for _ in 0..OFFLINE_TICKS_BEFORE_END {
            assert!(second.update(&offline, now).is_none());
        }
        assert_eq!(second.active_totals(), (9, 10));

        // Reconnect mid-session: continue from the persisted baseline.
        second.update(&snap(ConnectionState::Connected, 20, 18, 2, 3.2), now);
        assert_eq!(second.active_totals(), (18, 20));

        // Pad reset finalizes the full session exactly once and clears active.
        let rec = second
            .update(&snap(ConnectionState::Connected, 0, 0, 0, 0.0), now)
            .expect("finished on reset");
        assert_eq!(rec.elapsed_s, 20);
        assert_eq!(rec.distance_m, 18);
        assert_eq!(rec.energy_kcal, 2);
        second.save_active(&active_path).unwrap();
        assert!(!active_path.exists());
        assert!(load_active(&active_path).is_none());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn active_totals_are_attributed_to_the_last_observation_day() {
        let now = Local::now();
        let today = now.date_naive();
        let yesterday = today - chrono::Duration::days(1);
        let mut tracker = SessionTracker::default();
        tracker.update(&snap(ConnectionState::Connected, 60, 50, 1, 3.0), now);
        assert_eq!(tracker.active_totals_for(today), (50, 60));
        assert_eq!(tracker.active_totals_for(yesterday), (0, 0));
    }

    #[test]
    fn append_and_today_totals_roundtrip() {
        let base = temp_base("totals");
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
            ..Default::default()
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

    #[test]
    fn load_and_edit_session_metadata() {
        let base = temp_base("metadata");
        let path = base.join("sessions.jsonl");
        let now = Local::now();
        let legacy = format!(
            r#"{{"started_at":"{}","ended_at":"{}","elapsed_s":60,"distance_m":53,"energy_kcal":4,"avg_speed_kmh":3.18,"max_speed_kmh":3.2}}"#,
            now.to_rfc3339(),
            now.to_rfc3339()
        );
        fs::create_dir_all(&base).unwrap();
        fs::write(&path, format!("{legacy}\n")).unwrap();

        let sessions = load_sessions(&path);
        assert_eq!(sessions.len(), 1);
        let id = sessions[0].id.clone();
        assert!(id.starts_with("wp-"));
        assert_eq!(sessions[0].profile_id, "default");
        assert_eq!(sessions[0].activity, "walking");
        assert_eq!(sessions[0].notes, "");

        assert!(update_session_meta(&path, &id, "treadmill walk", "felt good").unwrap());
        let sessions = load_sessions(&path);
        assert_eq!(sessions[0].activity, "treadmill walk");
        assert_eq!(sessions[0].notes, "felt good");
        assert!(!update_session_meta(&path, "missing", "x", "y").unwrap());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn upsert_replaces_partial_record_and_migration_removes_it() {
        let base = temp_base("dedup");
        let path = base.join("sessions.jsonl");
        let now = Local::now();
        let started = now - chrono::Duration::seconds(60);
        let partial = SessionRecord {
            started_at: started.to_rfc3339(),
            ended_at: (now - chrono::Duration::seconds(30)).to_rfc3339(),
            elapsed_s: 30,
            distance_m: 25,
            energy_kcal: 2,
            avg_speed_kmh: 3.0,
            max_speed_kmh: 3.2,
            ..Default::default()
        };
        append_record(&path, &partial).unwrap();

        // A later full record for the same pad session (start within 5 s)
        // replaces the partial record instead of appending a duplicate.
        let full = SessionRecord {
            started_at: (started + chrono::Duration::milliseconds(900)).to_rfc3339(),
            ended_at: now.to_rfc3339(),
            elapsed_s: 60,
            distance_m: 53,
            energy_kcal: 4,
            avg_speed_kmh: 3.18,
            max_speed_kmh: 3.2,
            ..Default::default()
        };
        let outcome = upsert_record(&path, &full).unwrap();
        assert_eq!(outcome.replaced, Some(partial.clone()));
        let raw = fs::read_to_string(&path).unwrap();
        assert_eq!(raw.lines().count(), 1);
        assert_eq!(
            serde_json::from_str::<SessionRecord>(raw.lines().next().unwrap()).unwrap(),
            full
        );

        // A different session (start far apart) is appended.
        let other = SessionRecord {
            started_at: (started + chrono::Duration::seconds(120)).to_rfc3339(),
            ended_at: (now + chrono::Duration::seconds(60)).to_rfc3339(),
            elapsed_s: 60,
            distance_m: 53,
            energy_kcal: 4,
            avg_speed_kmh: 3.18,
            max_speed_kmh: 3.2,
            ..Default::default()
        };
        let outcome = upsert_record(&path, &other).unwrap();
        assert_eq!(outcome.replaced, None);
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 2);

        // Startup migration removes a completed partial that matches the
        // persisted active session start.
        let removed = remove_matching_record(&path, &full.started_at).unwrap();
        assert_eq!(removed, Some(full));
        let raw = fs::read_to_string(&path).unwrap();
        assert_eq!(raw.lines().count(), 1);
        assert!(raw.contains(&other.started_at));
        let _ = fs::remove_dir_all(&base);
    }
}
