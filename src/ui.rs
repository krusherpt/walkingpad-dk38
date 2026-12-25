//! egui controller GUI.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use eframe::egui;
use egui::{Color32, CornerRadius, Margin, RichText, Stroke};
use tokio::sync::mpsc::UnboundedSender;

use crate::ble::BleCommand;
use crate::ftms::ControlCommand;
use crate::history::{self, SessionRecord};
use crate::profiles::{Profile, ProfileStore, Sex};
use crate::state::{ConnectionState, PadState, SharedState};
use crate::units;

const BG: Color32 = Color32::from_rgb(18, 20, 25);
const CARD: Color32 = Color32::from_rgb(28, 31, 39);
const CARD_ALT: Color32 = Color32::from_rgb(35, 39, 48);
const BORDER: Color32 = Color32::from_rgb(55, 60, 72);
const FG: Color32 = Color32::from_rgb(232, 236, 244);
const MUTED: Color32 = Color32::from_rgb(150, 158, 172);
const ACCENT: Color32 = Color32::from_rgb(88, 210, 145);
const WARN: Color32 = Color32::from_rgb(240, 190, 90);
const ERR: Color32 = Color32::from_rgb(240, 110, 110);
const BLUE: Color32 = Color32::from_rgb(125, 170, 250);

#[derive(Debug, Clone, Copy)]
enum ControlRequest {
    Start { target: f64 },
    Single(ControlCommand),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Dashboard,
    History,
    Profiles,
}

const LB_PER_KG: f64 = 2.204_622_621_848_776;
const CM_PER_INCH: f64 = 2.54;
const METERS_PER_MILE: f64 = 1609.344;

#[derive(Debug, Clone)]
struct ProfileForm {
    id: String,
    name: String,
    weight_lb: f64,
    height_in: f64,
    birth_year: String,
    sex: Sex,
    daily_goal_minutes: u32,
    daily_goal_miles: f64,
    notes: String,
    created_at: String,
}

impl ProfileForm {
    fn from_profile(p: &Profile) -> Self {
        Self {
            id: p.id.clone(),
            name: p.name.clone(),
            weight_lb: p.weight_kg * LB_PER_KG,
            height_in: p.height_cm.map(|cm| cm / CM_PER_INCH).unwrap_or(0.0),
            birth_year: p.birth_year.map(|y| y.to_string()).unwrap_or_default(),
            sex: p.sex,
            daily_goal_minutes: p.daily_goal_minutes,
            daily_goal_miles: p.daily_goal_distance_m as f64 / METERS_PER_MILE,
            notes: p.notes.clone(),
            created_at: p.created_at.clone(),
        }
    }

    fn to_profile(&self) -> Profile {
        let height_cm = (self.height_in > 0.0).then_some(self.height_in * CM_PER_INCH);
        let weight_kg = if self.weight_lb > 0.0 && self.weight_lb.is_finite() {
            self.weight_lb / LB_PER_KG
        } else {
            70.0
        };
        Profile {
            id: self.id.clone(),
            name: if self.name.trim().is_empty() {
                "Unnamed".to_string()
            } else {
                self.name.trim().to_string()
            },
            weight_kg,
            height_cm,
            birth_year: self.birth_year.trim().parse::<u16>().ok(),
            sex: self.sex,
            daily_goal_minutes: self.daily_goal_minutes,
            daily_goal_distance_m: (self.daily_goal_miles.max(0.0) * METERS_PER_MILE).round() as u32,
            notes: self.notes.clone(),
            created_at: self.created_at.clone(),
        }
    }

    fn bmi(&self) -> Option<f64> {
        if self.height_in <= 0.0 || self.weight_lb <= 0.0 {
            return None;
        }
        self.to_profile().bmi()
    }

    fn age(&self) -> Option<u32> {
        self.to_profile().age()
    }
}

#[derive(Debug, Clone)]
struct SessionEdit {
    id: String,
    activity: String,
    notes: String,
}

pub struct App {
    state: SharedState,
    tx: UnboundedSender<BleCommand>,
    selector: String,
    discord_enabled: bool,
    discord_client_id: String,
    speed_slider: f64,
    slider_touched: bool,
    show_settings: bool,
    initialized: bool,
    pending_confirm: Option<ControlRequest>,
    tray: Option<crate::tray::TrayHandle>,
    last_tray_key: String,
    view: View,
    profiles: ProfileStore,
    profiles_path: PathBuf,
    profile_form: ProfileForm,
    profile_dirty: bool,
    sessions: Vec<SessionRecord>,
    sessions_path: PathBuf,
    last_sessions_load: Instant,
    session_edit: Option<SessionEdit>,
    history_profile_filter: Option<String>,
    history_search: String,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        state: SharedState,
        tx: UnboundedSender<BleCommand>,
        selector: String,
        initial_view: &str,
    ) -> Self {
        setup_style(&cc.egui_ctx);
        let (enabled, client_id, target) = {
            let st = state.lock().unwrap();
            (st.discord.enabled, st.discord.client_id.clone(), st.target_speed)
        };
        let profiles = ProfileStore::load_or_default();
        let profile_form = ProfileForm::from_profile(profiles.active());
        {
            let mut st = state.lock().unwrap();
            st.active_profile_id = profiles.active_id.clone();
        }
        let sessions_path = history::default_history_path();
        let sessions = history::load_sessions(&sessions_path);
        let tray = crate::tray::start(state.clone(), tx.clone(), cc.egui_ctx.clone());
        Self {
            state,
            tx,
            selector,
            discord_enabled: enabled,
            discord_client_id: client_id,
            speed_slider: units::kmh_to_mph(target),
            slider_touched: false,
            show_settings: false,
            initialized: false,
            pending_confirm: None,
            tray,
            last_tray_key: String::new(),
            view: match initial_view {
                "history" => View::History,
                "profiles" => View::Profiles,
                _ => View::Dashboard,
            },
            profiles_path: crate::profiles::default_profiles_path(),
            profiles,
            profile_form,
            profile_dirty: false,
            sessions,
            sessions_path,
            last_sessions_load: Instant::now(),
            session_edit: None,
            history_profile_filter: None,
            history_search: String::new(),
        }
    }

    fn send(&self, cmd: BleCommand) {
        let _ = self.tx.send(cmd);
    }

    fn dispatch_control(&self, req: ControlRequest) {
        match req {
            ControlRequest::Start { target } => {
                self.send(BleCommand::Control(ControlCommand::SetTargetSpeed(target)));
                self.send(BleCommand::Control(ControlCommand::StartOrResume));
            }
            ControlRequest::Single(cmd) => self.send(BleCommand::Control(cmd)),
        }
    }

    fn request_control(&mut self, st: &PadState, req: ControlRequest) {
        if st.control_allowed && !st.vendor_control {
            self.pending_confirm = Some(req);
        } else {
            self.dispatch_control(req);
        }
    }

    fn reload_sessions(&mut self) {
        self.sessions = history::load_sessions(&self.sessions_path);
        self.last_sessions_load = Instant::now();
    }

    fn persist_profiles(&mut self, event: &str) {
        self.profiles.normalize();
        match self.profiles.save(&self.profiles_path) {
            Ok(()) => {
                self.state.lock().unwrap().active_profile_id = self.profiles.active_id.clone();
                crate::state::push_event(&self.state, event);
            }
            Err(e) => crate::state::push_event(&self.state, format!("Profiles save failed: {e}")),
        }
    }

    fn select_profile(&mut self, id: &str) {
        if self.profiles.set_active(id) {
            self.profile_form = ProfileForm::from_profile(self.profiles.active());
            self.profile_dirty = false;
            let name = self.profiles.active().name.clone();
            self.persist_profiles(&format!("Active profile: {name}"));
        }
    }

    fn save_profile_form(&mut self) {
        let profile = self.profile_form.to_profile();
        if let Some(slot) = self.profiles.profiles.iter_mut().find(|p| p.id == profile.id) {
            *slot = profile;
        } else {
            self.profiles.profiles.push(profile);
        }
        self.profiles.active_id = self.profile_form.id.clone();
        self.profiles.normalize();
        self.profile_form = ProfileForm::from_profile(self.profiles.active());
        self.profile_dirty = false;
        let name = self.profiles.active().name.clone();
        self.persist_profiles(&format!("Profile saved: {name}"));
    }

    fn new_profile(&mut self) {
        let id = self.profiles.add("New profile");
        self.profiles.set_active(&id);
        self.profile_form = ProfileForm::from_profile(self.profiles.active());
        self.profile_dirty = false;
        self.persist_profiles("New profile created");
    }

    fn delete_active_profile(&mut self) {
        let id = self.profiles.active_id.clone();
        if self.profiles.remove(&id) {
            self.profile_form = ProfileForm::from_profile(self.profiles.active());
            self.profile_dirty = false;
            self.persist_profiles("Profile removed");
        }
    }

    /// (sessions, distance_m, elapsed_s, energy_kcal) for completed sessions.
    fn profile_totals(&self, profile_id: &str) -> (u32, u32, u64, u32) {
        let mut count = 0u32;
        let mut distance_m = 0u32;
        let mut elapsed_s = 0u64;
        let mut energy_kcal = 0u32;
        for s in &self.sessions {
            if s.profile_id == profile_id {
                count = count.saturating_add(1);
                distance_m = distance_m.saturating_add(s.distance_m);
                elapsed_s = elapsed_s.saturating_add(s.elapsed_s as u64);
                energy_kcal = energy_kcal.saturating_add(s.energy_kcal);
            }
        }
        (count, distance_m, elapsed_s, energy_kcal)
    }

    fn profile_today(&self, profile_id: &str, st: &PadState) -> (u32, u64) {
        if profile_id == st.active_profile_id {
            return (st.today_distance_m, st.today_elapsed_s);
        }
        let today = Local::now().date_naive();
        let mut distance_m = 0u32;
        let mut elapsed_s = 0u64;
        for s in &self.sessions {
            if s.profile_id != profile_id {
                continue;
            }
            if parse_local(&s.ended_at)
                .map(|dt| dt.date_naive() == today)
                .unwrap_or(false)
            {
                distance_m = distance_m.saturating_add(s.distance_m);
                elapsed_s = elapsed_s.saturating_add(s.elapsed_s as u64);
            }
        }
        (distance_m, elapsed_s)
    }

    fn history_view(&mut self, ui: &mut egui::Ui, st: &PadState) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Session history").size(18.0).strong().color(FG));
            if ui.button("Refresh").clicked() {
                self.reload_sessions();
            }
            ui.separator();
            let selected = match &self.history_profile_filter {
                None => "All profiles".to_string(),
                Some(id) => self.profiles.profile_name(id),
            };
            egui::ComboBox::from_id_salt("history-profile-filter")
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(self.history_profile_filter.is_none(), "All profiles")
                        .clicked()
                    {
                        self.history_profile_filter = None;
                    }
                    for p in &self.profiles.profiles {
                        let selected = self.history_profile_filter.as_deref() == Some(p.id.as_str());
                        if ui.selectable_label(selected, &p.name).clicked() {
                            self.history_profile_filter = Some(p.id.clone());
                        }
                    }
                });
            ui.add(
                egui::TextEdit::singleline(&mut self.history_search)
                    .desired_width(180.0)
                    .hint_text("Search activity or notes"),
            );
        });
        ui.add_space(6.0);

        if st.data.elapsed_s.unwrap_or(0) > 0 || st.data.total_distance_m.unwrap_or(0) > 0 {
            let profile_name = self.profiles.profile_name(&st.active_profile_id);
            card(ui, CARD_ALT, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("● In progress").strong().color(ACCENT));
                    ui.label(RichText::new(format!("Profile: {profile_name}")).size(11.0).color(MUTED));
                    ui.label(RichText::new("walking").size(11.0).color(BLUE));
                });
                ui.label(
                    RichText::new(format!(
                        "{:.1} mph · {:.2} mi · {} · {} kcal",
                        units::kmh_to_mph(st.data.speed_kmh()),
                        st.data.distance_miles(),
                        st.data
                            .elapsed_s
                            .map(|s| fmt_secs(s as u64))
                            .unwrap_or_else(|| "—".to_string()),
                        st.data.total_energy_kcal.unwrap_or(0)
                    ))
                    .color(FG),
                );
                ui.label(
                    RichText::new("Notes/activity can be edited once the session completes.")
                        .size(11.0)
                        .color(MUTED),
                );
            });
            ui.add_space(8.0);
        }

        let summary_profile = self
            .history_profile_filter
            .clone()
            .unwrap_or_else(|| self.profiles.active_id.clone());
        let summary_name = self.profiles.profile_name(&summary_profile);
        let (count, distance_m, elapsed_s, energy_kcal) = self.profile_totals(&summary_profile);
        card(ui, CARD, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(format!("{summary_name} — all time")).strong().color(FG));
                ui.label(
                    RichText::new(format!(
                        "{count} sessions · {:.2} mi · {} · {energy_kcal} kcal",
                        units::meters_to_miles(distance_m as f64),
                        fmt_secs(elapsed_s)
                    ))
                    .color(MUTED),
                );
            });
        });
        ui.add_space(8.0);

        let filter = self.history_profile_filter.clone();
        let search = self.history_search.trim().to_lowercase();
        let mut rows: Vec<SessionRecord> = self
            .sessions
            .iter()
            .filter(|s| {
                let profile_ok = filter
                    .as_deref()
                    .map(|id| s.profile_id == id)
                    .unwrap_or(true);
                if !profile_ok {
                    return false;
                }
                if search.is_empty() {
                    return true;
                }
                let haystack = format!(
                    "{} {} {}",
                    s.activity,
                    s.notes,
                    self.profiles.profile_name(&s.profile_id)
                )
                .to_lowercase();
                haystack.contains(&search)
            })
            .cloned()
            .collect();
        rows.sort_by(|a, b| b.started_at.cmp(&a.started_at));

        if rows.is_empty() {
            ui.label(
                RichText::new("No completed sessions match. Completed walks appear here once the pad resets or disconnects.")
                    .color(MUTED),
            );
            return;
        }

        let mut edit_request = None;
        for s in rows {
            let profile_name = self.profiles.profile_name(&s.profile_id);
            let started = parse_local(&s.started_at)
                .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_else(|| s.started_at.clone());
            let ended = parse_local(&s.ended_at)
                .map(|dt| dt.format("%H:%M").to_string())
                .unwrap_or_default();
            let avg_mph = units::kmh_to_mph(s.avg_speed_kmh);
            let max_mph = units::kmh_to_mph(s.max_speed_kmh);
            card(ui, CARD, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(started.clone()).strong().color(FG));
                    if !ended.is_empty() {
                        ui.label(RichText::new(format!("→ {ended}")).size(11.0).color(MUTED));
                    }
                    ui.label(RichText::new(s.activity.clone()).size(11.0).color(BLUE));
                    ui.label(
                        RichText::new(format!("Profile: {profile_name}"))
                            .size(11.0)
                            .color(MUTED),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Edit").clicked() {
                            edit_request = Some(SessionEdit {
                                id: s.id.clone(),
                                activity: s.activity.clone(),
                                notes: s.notes.clone(),
                            });
                        }
                    });
                });
                ui.label(
                    RichText::new(format!(
                        "{} · {:.2} mi · avg {:.1} mph · max {:.1} mph · {} kcal",
                        fmt_secs(s.elapsed_s as u64),
                        units::meters_to_miles(s.distance_m as f64),
                        avg_mph,
                        max_mph,
                        s.energy_kcal
                    ))
                    .size(12.0)
                    .color(FG),
                );
                if !s.notes.trim().is_empty() {
                    ui.label(RichText::new(format!("Notes: {}", s.notes)).size(12.0).color(MUTED));
                }
                if !s.tags.is_empty() {
                    ui.label(
                        RichText::new(format!("Tags: {}", s.tags.join(", ")))
                            .size(11.0)
                            .color(MUTED),
                    );
                }
            });
        }
        if let Some(edit) = edit_request {
            self.session_edit = Some(edit);
        }
    }

    fn profiles_view(&mut self, ui: &mut egui::Ui, st: &PadState) {
        let active_id = self.profiles.active_id.clone();
        let active_name = self.profiles.active().name.clone();
        let mut switch_to: Option<String> = None;
        let mut new_requested = false;
        let mut delete_requested = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Profiles").size(18.0).strong().color(FG));
            egui::ComboBox::from_id_salt("profile-select")
                .selected_text(active_name)
                .show_ui(ui, |ui| {
                    for p in &self.profiles.profiles {
                        if ui.selectable_label(p.id == active_id, &p.name).clicked() {
                            switch_to = Some(p.id.clone());
                        }
                    }
                });
            if ui.button("New profile").clicked() {
                new_requested = true;
            }
            if self.profiles.profiles.len() > 1
                && ui
                    .add(egui::Button::new(RichText::new("Delete").color(ERR)))
                    .clicked()
            {
                delete_requested = true;
            }
        });
        if let Some(id) = switch_to {
            self.select_profile(&id);
        }
        if new_requested {
            self.new_profile();
        }
        if delete_requested {
            self.delete_active_profile();
        }
        ui.add_space(6.0);

        let profile_id = self.profiles.active_id.clone();
        let (today_distance_m, today_elapsed_s) = self.profile_today(&profile_id, st);
        let (count, distance_m, elapsed_s, energy_kcal) = self.profile_totals(&profile_id);
        let goal_minutes = self.profiles.active().daily_goal_minutes.max(1) as u64 * 60;
        let goal_distance_m = self.profiles.active().daily_goal_distance_m.max(1) as f64;

        ui.columns(2, |cols| {
            card(&mut cols[0], CARD, |ui| {
                ui.label(RichText::new("Today").strong().color(FG));
                let time_ratio = (today_elapsed_s as f64 / goal_minutes as f64).clamp(0.0, 1.0);
                ui.label(
                    RichText::new(format!(
                        "{} / {} goal",
                        fmt_secs(today_elapsed_s),
                        fmt_secs(goal_minutes)
                    ))
                    .size(12.0)
                    .color(MUTED),
                );
                ui.add(
                    egui::ProgressBar::new(time_ratio as f32)
                        .desired_width(220.0)
                        .show_percentage(),
                );
                let dist_ratio = (today_distance_m as f64 / goal_distance_m).clamp(0.0, 1.0);
                ui.label(
                    RichText::new(format!(
                        "{:.2} / {:.2} mi goal",
                        units::meters_to_miles(today_distance_m as f64),
                        units::meters_to_miles(goal_distance_m)
                    ))
                    .size(12.0)
                    .color(MUTED),
                );
                ui.add(
                    egui::ProgressBar::new(dist_ratio as f32)
                        .desired_width(220.0)
                        .show_percentage(),
                );
            });
            card(&mut cols[1], CARD, |ui| {
                ui.label(RichText::new("All time").strong().color(FG));
                info_line(ui, "Sessions", &count.to_string());
                info_line(
                    ui,
                    "Distance",
                    &format!("{:.2} mi", units::meters_to_miles(distance_m as f64)),
                );
                info_line(ui, "Duration", &fmt_secs(elapsed_s));
                info_line(ui, "Energy", &format!("{energy_kcal} kcal"));
            });
        });
        ui.add_space(10.0);

        let mut save_requested = false;
        card(ui, CARD, |ui| {
            ui.label(RichText::new("Edit profile").strong().color(FG));
            ui.add_space(4.0);
            let mut changed = false;
            egui::Grid::new("profile-form")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label(RichText::new("Name").color(MUTED));
                    changed |= ui
                        .add(
                            egui::TextEdit::singleline(&mut self.profile_form.name)
                                .desired_width(260.0),
                        )
                        .changed();
                    ui.end_row();

                    ui.label(RichText::new("Weight (lb)").color(MUTED));
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut self.profile_form.weight_lb)
                                .speed(0.5)
                                .range(50.0..=600.0)
                                .fixed_decimals(1),
                        )
                        .changed();
                    ui.end_row();

                    ui.label(RichText::new("Height (in, 0 = unset)").color(MUTED));
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut self.profile_form.height_in)
                                .speed(0.5)
                                .range(0.0..=96.0)
                                .fixed_decimals(1),
                        )
                        .changed();
                    ui.end_row();

                    ui.label(RichText::new("Birth year").color(MUTED));
                    changed |= ui
                        .add(
                            egui::TextEdit::singleline(&mut self.profile_form.birth_year)
                                .desired_width(80.0)
                                .hint_text("1990"),
                        )
                        .changed();
                    ui.end_row();

                    ui.label(RichText::new("Sex").color(MUTED));
                    egui::ComboBox::from_id_salt("profile-sex")
                        .selected_text(self.profile_form.sex.label())
                        .show_ui(ui, |ui| {
                            for sex in Sex::ALL {
                                if ui
                                    .selectable_label(self.profile_form.sex == sex, sex.label())
                                    .clicked()
                                {
                                    self.profile_form.sex = sex;
                                    changed = true;
                                }
                            }
                        });
                    ui.end_row();

                    ui.label(RichText::new("Daily goal (minutes)").color(MUTED));
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut self.profile_form.daily_goal_minutes)
                                .speed(1)
                                .range(0..=600),
                        )
                        .changed();
                    ui.end_row();

                    ui.label(RichText::new("Daily goal (mi)").color(MUTED));
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut self.profile_form.daily_goal_miles)
                                .speed(0.1)
                                .range(0.0..=50.0)
                                .fixed_decimals(2),
                        )
                        .changed();
                    ui.end_row();

                    ui.label(RichText::new("Notes").color(MUTED));
                    changed |= ui
                        .add(
                            egui::TextEdit::multiline(&mut self.profile_form.notes)
                                .desired_width(320.0)
                                .desired_rows(3)
                                .hint_text("Injuries, preferences, reminders…"),
                        )
                        .changed();
                    ui.end_row();
                });
            if changed {
                self.profile_dirty = true;
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        self.profile_dirty,
                        egui::Button::new(RichText::new("Save profile").strong()),
                    )
                    .clicked()
                {
                    save_requested = true;
                }
                if self.profile_dirty {
                    ui.label(RichText::new("Unsaved changes").size(11.0).color(WARN));
                }
                if let Some(bmi) = self.profile_form.bmi() {
                    ui.label(
                        RichText::new(format!("BMI {bmi:.1}")).size(11.0).color(MUTED),
                    );
                }
                if let Some(age) = self.profile_form.age() {
                    ui.label(RichText::new(format!("Age {age}")).size(11.0).color(MUTED));
                }
            });
        });
        if save_requested {
            self.save_profile_form();
        }
    }

    fn session_edit_window(&mut self, ctx: &egui::Context) {
        let mut open = true;
        let mut save_payload: Option<(String, String, String)> = None;
        let mut cancel = false;
        if let Some(edit) = self.session_edit.as_mut() {
            egui::Window::new("Edit session")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .open(&mut open)
                .show(ctx, |ui| {
                    ui.label(RichText::new("Activity").color(MUTED));
                    ui.add(
                        egui::TextEdit::singleline(&mut edit.activity)
                            .desired_width(300.0)
                            .hint_text("walking, treadmill walk, recovery…"),
                    );
                    ui.label(RichText::new("Notes — how did it feel?").color(MUTED));
                    ui.add(
                        egui::TextEdit::multiline(&mut edit.notes)
                            .desired_width(320.0)
                            .desired_rows(4),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button(RichText::new("Save").strong()).clicked() {
                            save_payload = Some((
                                edit.id.clone(),
                                edit.activity.clone(),
                                edit.notes.clone(),
                            ));
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                });
        }
        if let Some((id, activity, notes)) = save_payload {
            match history::update_session_meta(&self.sessions_path, &id, &activity, &notes) {
                Ok(true) => {
                    self.reload_sessions();
                    crate::state::push_event(&self.state, "Session details updated");
                }
                Ok(false) => {
                    crate::state::push_event(&self.state, "Session not found on disk");
                }
                Err(e) => {
                    crate::state::push_event(&self.state, format!("Session update failed: {e}"));
                }
            }
            self.session_edit = None;
        } else if cancel || !open {
            self.session_edit = None;
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, root_ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let st = { self.state.lock().unwrap().clone() };

        if !self.initialized {
            self.speed_slider = units::kmh_to_mph(st.target_speed);
            self.initialized = true;
        }

        // Push UI-owned Discord settings into shared state (the Discord thread polls it).
        {
            let mut s = self.state.lock().unwrap();
            if s.discord.enabled != self.discord_enabled {
                s.discord.enabled = self.discord_enabled;
            }
            if s.discord.client_id != self.discord_client_id {
                s.discord.client_id = self.discord_client_id.clone();
            }
        }

        let (min_speed_kmh, max_speed_kmh) = speed_bounds(&st);
        // Slider is shown in mph (the pad's native display unit), snapped to
        // 0.1 mph steps; state and control commands stay in km/h.
        let min_speed = (units::kmh_to_mph(min_speed_kmh) * 10.0).floor() / 10.0;
        let max_speed = (units::kmh_to_mph(max_speed_kmh) * 10.0).ceil() / 10.0;
        let step_speed = st
            .speed_range
            .as_ref()
            .map(|r| (units::kmh_to_mph(r.increment_kmh).max(0.1) * 10.0).round() / 10.0)
            .unwrap_or(0.1);
        let connected = st.connection == ConnectionState::Connected;
        if !connected {
            self.slider_touched = false;
        }
        if !self.slider_touched {
            // While the user has not grabbed the slider, follow the pad's live
            // speed / target so we never send an unintended speed change.
            self.speed_slider =
                units::kmh_to_mph(st.target_speed).clamp(min_speed, max_speed);
        }
        self.speed_slider = self.speed_slider.clamp(min_speed, max_speed);
        let control_ready = connected && st.control_allowed;
        if self.view != View::Dashboard && self.last_sessions_load.elapsed() >= Duration::from_secs(2)
        {
            self.reload_sessions();
        }
        let profile_name = self.profiles.active().name.clone();

        egui::Panel::top("header")
            .frame(egui::Frame::new().fill(BG).inner_margin(Margin::symmetric(16, 12)))
            .show(root_ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("WalkingPad DK-38").size(22.0).strong().color(FG));
                    let today = if st.today_distance_m == 0 && st.today_elapsed_s == 0 {
                        "Today —".to_string()
                    } else {
                        format!(
                            "Today {:.2} mi · {}",
                            units::meters_to_miles(st.today_distance_m as f64),
                            fmt_elapsed(st.today_elapsed_s.min(u16::MAX as u64) as u16)
                        )
                    };
                    ui.label(
                        RichText::new(format!(
                            "Lichico DK-38AB-2 · ESLinker · {today} · Profile: {profile_name}"
                        ))
                        .size(12.0)
                        .color(MUTED),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let color = status_style(st.connection);
                        ui.label(RichText::new(format!("● {}", st.connection.label())).color(color).strong());
                        let toggle_text = if st.connection == ConnectionState::Disconnected {
                            "Connect"
                        } else if st.connection.is_busy() {
                            "Cancel"
                        } else {
                            "Disconnect"
                        };
                        if ui
                            .add(
                                egui::Button::new(RichText::new(toggle_text).strong())
                                    .min_size(egui::vec2(96.0, 30.0)),
                            )
                            .clicked()
                        {
                            if st.connection == ConnectionState::Disconnected {
                                self.send(BleCommand::Connect {
                                    device: self.selector.clone(),
                                });
                            } else {
                                self.send(BleCommand::Disconnect);
                            }
                        }
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG).inner_margin(Margin::symmetric(16, 12)))
            .show(root_ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    // ---- navigation + settings toggle + error banner -------------------
                    ui.horizontal(|ui| {
                        for (view, label) in [
                            (View::Dashboard, "Dashboard"),
                            (View::History, "History"),
                            (View::Profiles, "Profiles"),
                        ] {
                            if ui
                                .selectable_label(
                                    self.view == view,
                                    RichText::new(label).strong(),
                                )
                                .clicked()
                            {
                                self.view = view;
                                if view != View::Dashboard {
                                    self.reload_sessions();
                                }
                            }
                        }
                        ui.separator();
                        let text = if self.show_settings {
                            "Hide settings"
                        } else {
                            "Settings"
                        };
                        if ui.button(text).clicked() {
                            self.show_settings = !self.show_settings;
                        }
                        if let Some(err) = &st.error {
                            ui.separator();
                            ui.label(RichText::new(err).color(ERR));
                        }
                    });

                    if self.show_settings {
                        ui.add_space(6.0);
                        card(ui, CARD, |ui| {
                            ui.label(RichText::new("Connection").strong().color(FG));
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Device name prefix or MAC").color(MUTED));
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.selector)
                                        .desired_width(240.0)
                                        .hint_text("ESLinker"),
                                );
                            });
                            ui.small(
                                RichText::new(
                                    "The pad advertises as ESLinker-XXXXXX. A Bluetooth address is matched exactly.",
                                )
                                .color(MUTED),
                            );

                            ui.add_space(8.0);
                            ui.separator();
                            ui.add_space(8.0);

                            ui.label(RichText::new("Discord activity").strong().color(FG));
                            ui.checkbox(
                                &mut self.discord_enabled,
                                "Publish current speed and distance to Discord activity",
                            );
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Application (client) ID").color(MUTED));
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.discord_client_id)
                                        .desired_width(240.0)
                                        .hint_text("Discord application ID"),
                                );
                            });
                            ui.small(
                                RichText::new(
                                    "Talks to the local Discord / Vesktop IPC socket. For a custom activity name, create an application in the Discord Developer Portal and paste its ID here.",
                                )
                                .color(MUTED),
                            );
                        });
                        ui.add_space(10.0);
                    }

                    match self.view {
                    View::Dashboard => {
                    // ---- hero: speed + metrics -----------------------------------------
                    ui.columns(2, |cols| {
                        card(&mut cols[0], CARD, |ui| {
                            ui.set_min_height(164.0);
                            ui.vertical_centered(|ui| {
                                ui.add_space(6.0);
                                ui.label(RichText::new("CURRENT SPEED").size(11.0).color(MUTED));
                                let speed = units::kmh_to_mph(st.data.speed_kmh());
                                ui.label(
                                    RichText::new(format!("{speed:.1}"))
                                        .size(76.0)
                                        .strong()
                                        .color(if speed > 0.05 { ACCENT } else { FG }),
                                );
                                ui.label(RichText::new("mph").size(15.0).color(MUTED));
                                ui.add_space(2.0);
                                ui.label(
                                    RichText::new(format!(
                                        "Target {:.1} mph",
                                        units::kmh_to_mph(st.target_speed)
                                    ))
                                    .size(12.0)
                                    .color(MUTED),
                                );
                            });
                        });

                        cols[1].columns(2, |c| {
                            metric_tile(
                                &mut c[0],
                                "Distance",
                                &format!("{:.2}", st.data.distance_miles()),
                                "mi",
                                BLUE,
                            );
                            metric_tile(
                                &mut c[1],
                                "Elapsed",
                                &st.data
                                    .elapsed_s
                                    .map(fmt_elapsed)
                                    .unwrap_or_else(|| "—".to_string()),
                                "",
                                FG,
                            );
                        });
                        cols[1].add_space(8.0);
                        cols[1].columns(2, |c| {
                            metric_tile(
                                &mut c[0],
                                "Energy",
                                &st.data
                                    .total_energy_kcal
                                    .map(|k| k.to_string())
                                    .unwrap_or_else(|| "—".to_string()),
                                "kcal",
                                WARN,
                            );
                            metric_tile(
                                &mut c[1],
                                "Pace",
                                &fmt_pace(st.data.speed_kmh()),
                                "min/mi",
                                FG,
                            );
                        });
                    });

                    ui.add_space(10.0);

                    // ---- controls ------------------------------------------------------
                    card(ui, CARD, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Controls").strong().color(FG));
                            ui.separator();
                            let (text, color) = if !st.control_allowed {
                                ("Control: disabled (telemetry only)", MUTED)
                            } else if st.control_held {
                                ("Control: held", ACCENT)
                            } else if st.vendor_control && st.control_probed {
                                ("Control: vendor link ready (FFF1/FFF2)", ACCENT)
                            } else if connected {
                                ("Control: standby (engages on first command)", BLUE)
                            } else {
                                ("Control: not connected", MUTED)
                            };
                            ui.label(RichText::new(text).size(12.0).color(color));
                        });
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            let start = ui.add_enabled(
                                control_ready,
                                egui::Button::new(RichText::new("Start").size(15.0).strong())
                                    .min_size(egui::vec2(92.0, 38.0))
                                    .fill(Color32::from_rgb(34, 110, 74)),
                            );
                            if start.clicked() {
                                // Queue the target first, then start; the BLE task applies
                                // the target once the belt is actually moving.
                                self.request_control(
                                    &st,
                                    ControlRequest::Start {
                                        target: units::mph_to_kmh(self.speed_slider),
                                    },
                                );
                            }

                            let pause = ui.add_enabled(
                                control_ready,
                                egui::Button::new(RichText::new("Pause").size(15.0))
                                    .min_size(egui::vec2(84.0, 38.0)),
                            );
                            if pause.clicked() {
                                self.request_control(
                                    &st,
                                    ControlRequest::Single(ControlCommand::Pause),
                                );
                            }

                            let stop = ui.add_enabled(
                                control_ready,
                                egui::Button::new(RichText::new("Stop").size(15.0))
                                    .min_size(egui::vec2(84.0, 38.0))
                                    .fill(Color32::from_rgb(120, 42, 42)),
                            );
                            if stop.clicked() {
                                self.request_control(
                                    &st,
                                    ControlRequest::Single(ControlCommand::Stop),
                                );
                            }

                            ui.separator();
                            ui.label(RichText::new("Speed").color(MUTED));
                            let slider = ui.add_enabled(
                                control_ready,
                                egui::Slider::new(
                                    &mut self.speed_slider,
                                    min_speed..=max_speed,
                                )
                                .step_by(step_speed)
                                .fixed_decimals(1)
                                .suffix(" mph"),
                            );
                            if slider.changed() {
                                self.slider_touched = true;
                            }

                            let set = ui.add_enabled(
                                control_ready,
                                egui::Button::new(RichText::new("Set speed").strong()),
                            );
                            if set.clicked() {
                                self.request_control(
                                    &st,
                                    ControlRequest::Single(ControlCommand::SetTargetSpeed(
                                        units::mph_to_kmh(self.speed_slider),
                                    )),
                                );
                            }
                        });
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!(
                                "Speed bounds {:.1}–{:.1} mph from the pad's Supported Speed Range. Speed targets are sent only once the belt is moving (FTMS cold-start safety).",
                                min_speed, max_speed
                            ))
                            .size(11.0)
                            .color(MUTED),
                        );
                        if st.control_allowed {
                            ui.label(
                                RichText::new(
                                    "Belt control engages the ESLinker vendor link on the first command (asks for confirmation). That handshake stops/resets the current belt session.",
                                )
                                .size(11.0)
                                .color(WARN),
                            );
                        }
                    });

                    ui.add_space(10.0);

                    // ---- device + discord info ----------------------------------------
                    ui.columns(2, |cols| {
                        card(&mut cols[0], CARD, |ui| {
                            ui.set_min_height(150.0);
                            ui.label(RichText::new("Device").strong().color(FG));
                            ui.add_space(4.0);
                            info_line(ui, "Name", st.device.name.as_deref().unwrap_or("—"));
                            info_line(ui, "Address", st.device.address.as_deref().unwrap_or("—"));
                            info_line(ui, "Model", st.device.model.as_deref().unwrap_or("—"));
                            info_line(ui, "Firmware", st.device.firmware.as_deref().unwrap_or("—"));
                            info_line(ui, "Software", st.device.software.as_deref().unwrap_or("—"));
                            info_line(
                                ui,
                                "Manufacturer",
                                st.device.manufacturer.as_deref().unwrap_or("—"),
                            );
                            let features = st
                                .device
                                .features
                                .map(|f| {
                                    let mut parts = Vec::new();
                                    if f.supports_total_distance() {
                                        parts.push("distance");
                                    }
                                    if f.supports_expended_energy() {
                                        parts.push("energy");
                                    }
                                    if f.supports_elapsed_time() {
                                        parts.push("elapsed");
                                    }
                                    if f.supports_speed_target_setting() {
                                        parts.push("speed target");
                                    }
                                    parts.join(", ")
                                })
                                .unwrap_or_else(|| "—".to_string());
                            info_line(ui, "FTMS features", &features);
                            let age = st
                                .data_age()
                                .map(|a| format!("{:.1} s ago", a.as_secs_f32()))
                                .unwrap_or_else(|| "no data yet".to_string());
                            info_line(ui, "Last notification", &age);
                        });

                        card(&mut cols[1], CARD, |ui| {
                            ui.set_min_height(150.0);
                            ui.label(RichText::new("Discord activity").strong().color(FG));
                            ui.add_space(4.0);
                            if !self.discord_enabled {
                                ui.label(RichText::new("Disabled").color(MUTED));
                            } else if st.discord.connected {
                                ui.label(RichText::new("IPC connected").color(ACCENT));
                            } else {
                                ui.label(
                                    RichText::new(format!(
                                        "IPC not connected: {}",
                                        st.discord.last_error.as_deref().unwrap_or("waiting")
                                    ))
                                    .color(WARN),
                                );
                            }
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(
                                    st.discord
                                        .last_activity
                                        .as_deref()
                                        .unwrap_or("No activity published yet"),
                                )
                                .size(16.0)
                                .strong()
                                .color(FG),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(
                                    "Published as: speed on line 1, distance (and kcal) on line 2, session elapsed timer on line 3.",
                                )
                                .size(11.0)
                                .color(MUTED),
                            );
                            if let Some(err) = &st.discord.last_error {
                                ui.label(RichText::new(err).size(11.0).color(ERR));
                            }
                        });
                    });

                    ui.add_space(10.0);

                    // ---- plugins --------------------------------------------------------
                    card(ui, CARD, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Plugins").strong().color(FG));
                            ui.label(
                                RichText::new(format!("{} loaded", st.plugins.len()))
                                    .size(11.0)
                                    .color(MUTED),
                            );
                        });
                        ui.add_space(4.0);
                        if st.plugins.is_empty() {
                            ui.label(
                                RichText::new(
                                    "No plugins loaded. Put <name>/plugin.json under ~/.config/walkingpad-dk38/plugins or pass --plugin-dir.",
                                )
                                .size(11.0)
                                .color(MUTED),
                            );
                        }
                        for plugin in &st.plugins {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(if plugin.running { "●" } else { "○" })
                                        .color(if plugin.running { ACCENT } else { ERR }),
                                );
                                ui.label(RichText::new(&plugin.name).strong().color(FG));
                                if let Some(desc) = &plugin.description {
                                    ui.label(RichText::new(desc).size(11.0).color(MUTED));
                                }
                                if let Some(msg) = plugin.last_message.as_ref() {
                                    ui.label(RichText::new(msg).size(11.0).color(BLUE));
                                } else if let Some(err) = &plugin.last_error {
                                    ui.label(RichText::new(err).size(11.0).color(ERR));
                                }
                            });
                        }
                    });

                    ui.add_space(10.0);

                    // ---- event log ------------------------------------------------------
                    card(ui, CARD, |ui| {
                        ui.label(RichText::new("Events").strong().color(FG));
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical()
                            .max_height(150.0)
                            .stick_to_bottom(true)
                            .show(ui, |ui| {
                                if st.events.is_empty() {
                                    ui.label(RichText::new("No events yet.").color(MUTED));
                                }
                                for line in st.events.iter() {
                                    ui.label(
                                        RichText::new(line).monospace().size(12.0).color(MUTED),
                                    );
                                }
                            });
                    });
                    }
                    View::History => self.history_view(ui, &st),
                    View::Profiles => self.profiles_view(ui, &st),
                    }
                });
            });

        if let Some(req) = self.pending_confirm {
            let mut open = true;
            let action = match req {
                ControlRequest::Start { target } => {
                    format!("Start belt at {:.1} mph", units::kmh_to_mph(target))
                }
                ControlRequest::Single(ControlCommand::Pause) => "Pause belt".to_string(),
                ControlRequest::Single(ControlCommand::Stop) => "Stop belt".to_string(),
                ControlRequest::Single(ControlCommand::SetTargetSpeed(kmh)) => {
                    format!("Set speed to {:.1} mph", units::kmh_to_mph(kmh))
                }
                ControlRequest::Single(other) => format!("{other:?}"),
            };
            egui::Window::new("Engage belt control?")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .open(&mut open)
                .show(root_ui.ctx(), |ui| {
                    ui.label(
                        RichText::new(
                            "The ESLinker vendor handshake switches the pad out of FTMS telemetry and stops/resets the current belt session until a new speed target arrives.",
                        )
                        .color(WARN),
                    );
                    ui.add_space(4.0);
                    ui.label(RichText::new(format!("Requested: {action}")).strong());
                    ui.label(format!(
                        "Belt now: {:.1} mph · {:.2} mi · {}",
                        units::kmh_to_mph(st.data.speed_kmh()),
                        st.data.distance_miles(),
                        st.data
                            .elapsed_s
                            .map(fmt_elapsed)
                            .unwrap_or_else(|| "—".to_string())
                    ));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .button(RichText::new("Engage control & send").strong())
                            .clicked()
                        {
                            self.dispatch_control(req);
                            self.pending_confirm = None;
                        }
                        if ui.button("Cancel").clicked() {
                            self.pending_confirm = None;
                        }
                    });
                });
            if !open {
                self.pending_confirm = None;
            }
        }

        let ctx = root_ui.ctx().clone();
        self.session_edit_window(&ctx);

        if let Some(tray) = &self.tray {
            let key = format!(
                "{:?}|{:.1}|{:.2}|{}|{}",
                st.connection,
                st.data.speed_kmh(),
                st.data.distance_km(),
                st.control_allowed,
                st.vendor_control
            );
            if key != self.last_tray_key {
                let _ = tray.update(|_| {});
                self.last_tray_key = key;
            }
        }
        root_ui.ctx().request_repaint_after(Duration::from_millis(200));
    }
}

fn setup_style(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG;
    visuals.window_fill = CARD;
    visuals.extreme_bg_color = Color32::from_rgb(22, 24, 30);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals_of(egui::Theme::Dark, visuals);
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(10.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
    });
}

fn card<R>(ui: &mut egui::Ui, fill: Color32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(14))
        .show(ui, add)
        .inner
}

fn metric_tile(ui: &mut egui::Ui, title: &str, value: &str, unit: &str, color: Color32) {
    egui::Frame::new()
        .fill(CARD_ALT)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_min_height(62.0);
            ui.vertical(|ui| {
                ui.label(RichText::new(title.to_uppercase()).size(11.0).color(MUTED));
                ui.horizontal(|ui| {
                    ui.label(RichText::new(value).size(24.0).strong().color(color));
                    ui.label(RichText::new(unit).size(12.0).color(MUTED));
                });
            });
        });
}

fn info_line(ui: &mut egui::Ui, key: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("{key}:")).size(12.0).color(MUTED));
        ui.label(RichText::new(value).size(12.0).color(FG));
    });
}

fn status_style(state: ConnectionState) -> Color32 {
    match state {
        ConnectionState::Connected => ACCENT,
        ConnectionState::Scanning | ConnectionState::Connecting | ConnectionState::Reconnecting => WARN,
        ConnectionState::Disconnected => MUTED,
    }
}

fn speed_bounds(st: &PadState) -> (f64, f64) {
    match &st.speed_range {
        Some(range) => (
            range.min_kmh.max(0.5),
            range.max_kmh.max(range.min_kmh.max(0.5)),
        ),
        None => (0.5, 4.0),
    }
}

fn fmt_elapsed(secs: u16) -> String {
    let s = secs as u32;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

fn parse_local(value: &str) -> Option<DateTime<Local>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.with_timezone(&Local))
}

fn fmt_secs(total: u64) -> String {
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn fmt_pace(speed_kmh: f64) -> String {
    let mph = units::kmh_to_mph(speed_kmh);
    if mph < 0.05 {
        return "—".to_string();
    }
    let secs_per_mile = 3600.0 / mph;
    let min = (secs_per_mile / 60.0).floor() as u32;
    let sec = (secs_per_mile % 60.0).round() as u32;
    if sec >= 60 {
        format!("{}:{:02}", min + 1, 0)
    } else {
        format!("{min}:{sec:02}")
    }
}
