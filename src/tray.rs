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
        ToolTip {
            title: self.title(),
            description: "Walking pad tracker and belt controller".to_string(),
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
        vec![
            item("Show window", |t| t.show_window()).into(),
            item("Hide window", |t| t.hide_window()).into(),
            MenuItem::Separator,
            item("Start / Resume", |t| t.send(ControlCommand::StartOrResume)).into(),
            item("Pause", |t| t.send(ControlCommand::Pause)).into(),
            item("Stop", |t| t.send(ControlCommand::Stop)).into(),
            MenuItem::Separator,
            item("Quit", |t| {
                t.quit.store(true, Ordering::SeqCst);
                t.ctx.send_viewport_cmd(ViewportCommand::Close);
                t.ctx.request_repaint();
            })
            .into(),
        ]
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
