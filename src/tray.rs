//! System tray icon (KDE/freedesktop StatusNotifierItem via ksni).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use eframe::egui;
use egui::ViewportCommand;
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{MenuItem, StandardItem};
use ksni::{Icon, ToolTip, Tray};
use tokio::sync::mpsc::UnboundedSender;

use crate::ble::BleCommand;
use crate::ftms::ControlCommand;
use crate::state::{ConnectionState, SharedState};

pub type TrayHandle = Handle<TrayApp>;

static TRAY_ICON: LazyLock<Icon> = LazyLock::new(|| {
    let img = image::load_from_memory(include_bytes!("../assets/icon.png"))
        .expect("decode tray icon")
        .to_rgba8();
    let (width, height) = img.dimensions();
    let mut data = img.into_vec();
    for pixel in data.chunks_exact_mut(4) {
        pixel.rotate_right(1); // RGBA -> ARGB32 in network byte order
    }
    Icon {
        width: width as i32,
        height: height as i32,
        data,
    }
});

pub struct TrayApp {
    state: SharedState,
    tx: UnboundedSender<BleCommand>,
    ctx: egui::Context,
    quit: Arc<AtomicBool>,
}

impl TrayApp {
    fn show_window(&self) {
        self.ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        self.ctx.send_viewport_cmd(ViewportCommand::Focus);
        self.ctx.request_repaint();
    }

    fn hide_window(&self) {
        self.ctx
            .send_viewport_cmd(ViewportCommand::Visible(false));
    }

    fn send(&self, cmd: ControlCommand) {
        let _ = self.tx.send(BleCommand::Control(cmd));
        self.ctx.request_repaint();
    }
}

impl Tray for TrayApp {
    fn id(&self) -> String {
        "walkingpad-dk38".to_string()
    }

    fn title(&self) -> String {
        let st = self.state.lock().unwrap();
        if st.connection == ConnectionState::Connected {
            format!(
                "WalkingPad DK-38 — {:.1} km/h · {:.2} km",
                st.data.speed_kmh(),
                st.data.distance_km()
            )
        } else {
            format!("WalkingPad DK-38 — {}", st.connection.label())
        }
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        vec![TRAY_ICON.clone()]
    }

    fn tool_tip(&self) -> ToolTip {
        let note = {
            let st = self.state.lock().unwrap();
            if st.vendor_control {
                "Belt control ready"
            } else if st.control_allowed {
                "Open the app to engage belt control"
            } else {
                "Read-only tracking"
            }
        };
        ToolTip {
            title: self.title(),
            description: format!("Walking pad tracking · {note}"),
            icon_pixmap: vec![TRAY_ICON.clone()],
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.show_window();
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        fn item(label: &str, f: fn(&mut TrayApp)) -> StandardItem<TrayApp> {
            StandardItem {
                label: label.to_string(),
                activate: Box::new(f),
                ..Default::default()
            }
        }
        let (control_allowed, vendor_control) = {
            let st = self.state.lock().unwrap();
            (st.control_allowed, st.vendor_control)
        };
        let mut items: Vec<MenuItem<Self>> = vec![
            item("Show window", |t| t.show_window()).into(),
            item("Hide window", |t| t.hide_window()).into(),
            MenuItem::Separator,
        ];
        if control_allowed && vendor_control {
            items.push(item("Start / Resume", |t| t.send(ControlCommand::StartOrResume)).into());
            items.push(item("Pause", |t| t.send(ControlCommand::Pause)).into());
            items.push(item("Stop", |t| t.send(ControlCommand::Stop)).into());
        } else {
            let label = if control_allowed {
                "Open window to engage belt control"
            } else {
                "Read-only (telemetry only)"
            };
            items.push(
                StandardItem {
                    label: label.to_string(),
                    enabled: false,
                    ..Default::default()
                }
                .into(),
            );
        }
        items.push(MenuItem::Separator);
        items.push(
            item("Quit", |t| {
                t.quit.store(true, Ordering::SeqCst);
                t.ctx.send_viewport_cmd(ViewportCommand::Close);
                t.ctx.request_repaint();
            })
            .into(),
        );
        items
    }
}

/// Start the StatusNotifierItem tray service. Returns `None` if no tray host is available.
pub fn start(
    state: SharedState,
    tx: UnboundedSender<BleCommand>,
    ctx: egui::Context,
    quit: Arc<AtomicBool>,
) -> Option<TrayHandle> {
    let tray = TrayApp {
        state,
        tx,
        ctx,
        quit,
    };
    match tray.spawn() {
        Ok(handle) => Some(handle),
        Err(e) => {
            tracing::warn!("system tray unavailable: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::PadState;
    use std::sync::Mutex;

    fn tray_app(state: SharedState) -> TrayApp {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        TrayApp {
            state,
            tx,
            ctx: egui::Context::default(),
            quit: Arc::new(AtomicBool::new(false)),
        }
    }

    fn standard_items(tray: &TrayApp) -> Vec<(String, bool)> {
        tray.menu()
            .into_iter()
            .filter_map(|item| match item {
                MenuItem::Standard(item) => Some((item.label, item.enabled)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn control_entries_follow_engagement() {
        let state: SharedState = Arc::new(Mutex::new(PadState {
            control_allowed: false,
            ..Default::default()
        }));
        let tray = tray_app(state.clone());

        let items = standard_items(&tray);
        assert!(items
            .iter()
            .any(|(label, enabled)| label == "Read-only (telemetry only)" && !enabled));
        assert!(!items.iter().any(|(label, _)| label == "Start / Resume"));

        state.lock().unwrap().control_allowed = true;
        let items = standard_items(&tray);
        assert!(items.iter().any(|(label, enabled)| {
            label == "Open window to engage belt control" && !enabled
        }));
        assert!(!items.iter().any(|(label, _)| label == "Pause"));

        state.lock().unwrap().vendor_control = true;
        let items = standard_items(&tray);
        assert!(items
            .iter()
            .any(|(label, enabled)| label == "Start / Resume" && *enabled));
        assert!(items
            .iter()
            .any(|(label, enabled)| label == "Pause" && *enabled));
        assert!(items
            .iter()
            .any(|(label, enabled)| label == "Stop" && *enabled));
        assert!(items
            .iter()
            .any(|(label, enabled)| label == "Quit" && *enabled));
    }
}
