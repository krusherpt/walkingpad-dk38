//! egui controller GUI.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui;
use egui::{Color32, CornerRadius, Margin, RichText, Stroke};
use tokio::sync::mpsc::UnboundedSender;

use crate::ble::BleCommand;
use crate::ftms::ControlCommand;
use crate::state::{ConnectionState, PadState, SharedState};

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
    tray_quit: Arc<AtomicBool>,
    last_tray_key: String,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        state: SharedState,
        tx: UnboundedSender<BleCommand>,
        selector: String,
    ) -> Self {
        setup_style(&cc.egui_ctx);
        let (enabled, client_id, target) = {
            let st = state.lock().unwrap();
            (st.discord.enabled, st.discord.client_id.clone(), st.target_speed)
        };
        let tray_quit = Arc::new(AtomicBool::new(false));
        let tray = crate::tray::start(
            state.clone(),
            tx.clone(),
            cc.egui_ctx.clone(),
            tray_quit.clone(),
        );
        Self {
            state,
            tx,
            selector,
            discord_enabled: enabled,
            discord_client_id: client_id,
            speed_slider: target,
            slider_touched: false,
            show_settings: false,
            initialized: false,
            pending_confirm: None,
            tray,
            tray_quit,
            last_tray_key: String::new(),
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
}

impl eframe::App for App {
    fn ui(&mut self, root_ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let st = { self.state.lock().unwrap().clone() };

        // Window close button hides to the tray; the tray's Quit item sets the flag.
        let quit = self.tray_quit.load(Ordering::SeqCst);
        if self.tray.is_some()
            && !quit
            && root_ui
                .ctx()
                .input(|i| i.viewport().close_requested())
        {
            root_ui
                .ctx()
                .send_viewport_cmd(egui::ViewportCommand::CancelClose);
            root_ui
                .ctx()
                .send_viewport_cmd(egui::ViewportCommand::Visible(false));
            root_ui.ctx().request_repaint();
        }

        if !self.initialized {
            self.speed_slider = st.target_speed;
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

        let (min_speed, max_speed) = speed_bounds(&st);
        let step_speed = st
            .speed_range
            .as_ref()
            .map(|r| r.increment_kmh)
            .unwrap_or(0.1);
        let connected = st.connection == ConnectionState::Connected;
        if !connected {
            self.slider_touched = false;
        }
        if !self.slider_touched {
            // While the user has not grabbed the slider, follow the pad's live
            // speed / target so we never send an unintended speed change.
            self.speed_slider = st.target_speed.clamp(min_speed, max_speed);
        }
        self.speed_slider = self.speed_slider.clamp(min_speed, max_speed);
        let control_ready = connected && st.control_allowed;

        egui::Panel::top("header")
            .frame(egui::Frame::new().fill(BG).inner_margin(Margin::symmetric(16, 12)))
            .show(root_ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("WalkingPad DK-38").size(22.0).strong().color(FG));
                    let today = if st.today_distance_m == 0 && st.today_elapsed_s == 0 {
                        "Today —".to_string()
                    } else {
                        format!(
                            "Today {:.2} km · {}",
                            st.today_distance_m as f64 / 1000.0,
                            fmt_elapsed(st.today_elapsed_s.min(u16::MAX as u64) as u16)
                        )
                    };
                    ui.label(
                        RichText::new(format!("Lichico DK-38AB-2 · ESLinker · {today}"))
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
                    // ---- settings toggle + error banner --------------------------------
                    ui.horizontal(|ui| {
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

                    // ---- hero: speed + metrics -----------------------------------------
                    ui.columns(2, |cols| {
                        card(&mut cols[0], CARD, |ui| {
                            ui.set_min_height(164.0);
                            ui.vertical_centered(|ui| {
                                ui.add_space(6.0);
                                ui.label(RichText::new("CURRENT SPEED").size(11.0).color(MUTED));
                                let speed = st.data.speed_kmh();
                                ui.label(
                                    RichText::new(format!("{speed:.1}"))
                                        .size(76.0)
                                        .strong()
                                        .color(if speed > 0.05 { ACCENT } else { FG }),
                                );
                                ui.label(RichText::new("km/h").size(15.0).color(MUTED));
                                ui.add_space(2.0);
                                ui.label(
                                    RichText::new(format!("Target {:.1} km/h", st.target_speed))
                                        .size(12.0)
                                        .color(MUTED),
                                );
                            });
                        });

                        cols[1].columns(2, |c| {
                            metric_tile(
                                &mut c[0],
                                "Distance",
                                &format!("{:.2}", st.data.distance_km()),
                                "km",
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
                                "min/km",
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
                                        target: self.speed_slider,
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
                                .suffix(" km/h"),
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
                                        self.speed_slider,
                                    )),
                                );
                            }
                        });
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!(
                                "Speed bounds {:.1}–{:.1} km/h from the pad's Supported Speed Range. Speed targets are sent only once the belt is moving (FTMS cold-start safety).",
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
                });
            });

        if let Some(req) = self.pending_confirm {
            let mut open = true;
            let action = match req {
                ControlRequest::Start { target } => format!("Start belt at {target:.1} km/h"),
                ControlRequest::Single(ControlCommand::Pause) => "Pause belt".to_string(),
                ControlRequest::Single(ControlCommand::Stop) => "Stop belt".to_string(),
                ControlRequest::Single(ControlCommand::SetTargetSpeed(kmh)) => {
                    format!("Set speed to {kmh:.1} km/h")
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
                        "Belt now: {:.1} km/h · {:.2} km · {}",
                        st.data.speed_kmh(),
                        st.data.distance_km(),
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

fn fmt_pace(speed_kmh: f64) -> String {
    if speed_kmh < 0.05 {
        return "—".to_string();
    }
    let secs_per_km = 3600.0 / speed_kmh;
    let min = (secs_per_km / 60.0).floor() as u32;
    let sec = (secs_per_km % 60.0).round() as u32;
    if sec >= 60 {
        format!("{}:{:02}", min + 1, 0)
    } else {
        format!("{min}:{sec:02}")
    }
}
