//! User profiles and body metrics for walking sessions.
//!
//! Stored in `~/.config/walkingpad-dk38/profiles.json`. Profiles let one
//! desktop keep separate walking histories/goals for multiple people; the
//! active profile id is stamped onto new sessions by the history recorder.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::Local;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Sex {
    Male,
    Female,
    #[default]
    Unspecified,
}

impl Sex {
    pub const ALL: [Sex; 3] = [Sex::Unspecified, Sex::Male, Sex::Female];

    pub fn label(self) -> &'static str {
        match self {
            Sex::Male => "Male",
            Sex::Female => "Female",
            Sex::Unspecified => "Prefer not to say",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub id: String,
    pub name: String,
    /// Canonical SI; the GUI edits/display it in pounds.
    pub weight_kg: f64,
    /// Canonical SI; the GUI edits/display it in inches.
    pub height_cm: Option<f64>,
    pub birth_year: Option<u16>,
    pub sex: Sex,
    pub daily_goal_minutes: u32,
    /// Canonical meters; the GUI edits/display it in miles.
    pub daily_goal_distance_m: u32,
    pub notes: String,
    pub created_at: String,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            id: "default".to_string(),
            name: "Default".to_string(),
            weight_kg: 70.0,
            height_cm: None,
            birth_year: None,
            sex: Sex::Unspecified,
            daily_goal_minutes: 30,
            daily_goal_distance_m: 1609,
            notes: String::new(),
            created_at: Local::now().to_rfc3339(),
        }
    }
}

impl Profile {
    pub fn new(name: &str) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            name: if name.trim().is_empty() {
                "New profile".to_string()
            } else {
                name.trim().to_string()
            },
            created_at: Local::now().to_rfc3339(),
            ..Default::default()
        }
    }

    pub fn bmi(&self) -> Option<f64> {
        let height_m = self.height_cm? / 100.0;
        if height_m <= 0.5 {
            return None;
        }
        Some(self.weight_kg / (height_m * height_m))
    }

    pub fn age(&self) -> Option<u32> {
        let year = self.birth_year?;
        let current = chrono::Datelike::year(&Local::now()) as u32;
        (current >= year as u32).then_some(current - year as u32)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileStore {
    pub active_id: String,
    pub profiles: Vec<Profile>,
}

impl Default for ProfileStore {
    fn default() -> Self {
        let profile = Profile::default();
        Self {
            active_id: profile.id.clone(),
            profiles: vec![profile],
        }
    }
}

impl ProfileStore {
    pub fn load_or_default() -> Self {
        let path = default_profiles_path();
        match Self::load(&path) {
            Ok(store) => store,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => {
                tracing::warn!("profiles file {} unreadable ({e}); using default profile", path.display());
                Self::default()
            }
        }
    }

    pub fn load(path: &Path) -> std::io::Result<Self> {
        let raw = fs::read_to_string(path)?;
        let mut store: Self = serde_json::from_str(&raw)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        store.normalize();
        Ok(store)
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let mut file = fs::File::create(&tmp)?;
        serde_json::to_writer_pretty(&mut file, self).map_err(std::io::Error::other)?;
        file.write_all(b"\n")?;
        fs::rename(&tmp, path)
    }

    pub fn active(&self) -> &Profile {
        self.profiles
            .iter()
            .find(|p| p.id == self.active_id)
            .unwrap_or(&self.profiles[0])
    }

    pub fn profile(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    pub fn profile_name(&self, id: &str) -> String {
        self.profile(id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| if id.is_empty() { "Default".to_string() } else { id.to_string() })
    }

    /// Make `id` the active profile. Returns false if the profile does not exist.
    pub fn set_active(&mut self, id: &str) -> bool {
        if self.profiles.iter().any(|p| p.id == id) {
            self.active_id = id.to_string();
            true
        } else {
            false
        }
    }

    /// Create a new profile and return its id.
    pub fn add(&mut self, name: &str) -> String {
        let profile = Profile::new(name);
        let id = profile.id.clone();
        self.profiles.push(profile);
        id
    }

    /// Remove a profile. Refuses to remove the last profile. Returns true if removed.
    pub fn remove(&mut self, id: &str) -> bool {
        if self.profiles.len() <= 1 || !self.profiles.iter().any(|p| p.id == id) {
            return false;
        }
        self.profiles.retain(|p| p.id != id);
        if self.active_id == id {
            self.active_id = self.profiles[0].id.clone();
        }
        true
    }

    pub fn normalize(&mut self) {
        if self.profiles.is_empty() {
            self.profiles.push(Profile::default());
        }
        for profile in &mut self.profiles {
            if profile.id.trim().is_empty() {
                profile.id = Uuid::new_v4().to_string();
            }
            if profile.name.trim().is_empty() {
                profile.name = "Unnamed".to_string();
            }
            if profile.weight_kg <= 0.0 || !profile.weight_kg.is_finite() {
                profile.weight_kg = 70.0;
            }
        }
        if !self.profiles.iter().any(|p| p.id == self.active_id) {
            self.active_id = self.profiles[0].id.clone();
        }
    }
}

pub fn default_profiles_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("walkingpad-dk38").join("profiles.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> PathBuf {
        std::env::temp_dir()
            .join(format!("walkingpad-profiles-{tag}-{}", std::process::id()))
            .join("profiles.json")
    }

    #[test]
    fn default_store_roundtrips_and_normalizes() {
        let path = temp_path("roundtrip");
        let _ = fs::remove_dir_all(path.parent().unwrap());
        let store = ProfileStore::default();
        assert_eq!(store.active().id, "default");
        store.save(&path).unwrap();
        let loaded = ProfileStore::load(&path).unwrap();
        assert_eq!(loaded, store);

        // Corrupt/empty profile lists are repaired on load.
        fs::write(&path, r#"{"active_id":"missing","profiles":[]}"#).unwrap();
        let loaded = ProfileStore::load(&path).unwrap();
        assert_eq!(loaded.profiles.len(), 1);
        assert_eq!(loaded.active_id, loaded.profiles[0].id);
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn add_switch_remove_profiles() {
        let mut store = ProfileStore::default();
        let alice = store.add("Alice");
        let bob = store.add("Bob");
        assert_eq!(store.profiles.len(), 3);
        assert!(store.set_active(&alice));
        assert_eq!(store.active().name, "Alice");
        assert!(!store.set_active("nope"));
        assert_eq!(store.profile_name("missing"), "missing");

        // Removing the active profile falls back to another existing profile.
        assert!(store.remove(&alice));
        assert_eq!(store.profiles.len(), 2);
        assert_ne!(store.active_id, alice);
        assert!(store.profile(&bob).is_some());

        // The last profile cannot be removed.
        let remaining: Vec<String> = store.profiles.iter().map(|p| p.id.clone()).collect();
        for id in remaining {
            let _ = store.remove(&id);
        }
        assert_eq!(store.profiles.len(), 1);
        let last_id = store.active_id.clone();
        assert!(!store.remove(&last_id));
    }

    #[test]
    fn computes_bmi_and_age() {
        let mut profile = Profile::default();
        assert!(profile.bmi().is_none());
        profile.weight_kg = 70.0;
        profile.height_cm = Some(175.0);
        let bmi = profile.bmi().unwrap();
        assert!((bmi - 22.857).abs() < 0.01);
        profile.birth_year = Some(1990);
        assert!(profile.age().unwrap() >= 35);
    }
}
