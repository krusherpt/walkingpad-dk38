mod ble;
mod discord;
mod ftms;
mod history;
mod plugins;
mod profiles;
mod state;
mod tray;
mod ui;
mod units;

use std::fs::{File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use clap::Parser;
use tokio::sync::mpsc::unbounded_channel;

use crate::ble::{BleCommand, BleOptions};
use crate::ftms::ControlCommand;
use crate::state::{ConnectionState, PadState, SharedState};

/// Fallback Discord application ID so the activity works out of the box.
/// This ID belongs to the Feishin/Soundboard application, so it displays as
/// "Feishin"; override with --client-id, DISCORD_CLIENT_ID, or
/// `~/.config/walkingpad-dk38/discord-client-id` for a dedicated app name.
pub(crate) const DEFAULT_DISCORD_CLIENT_ID: &str = "1427646997648773230";

#[derive(Parser, Debug)]
#[command(
    name = "walkingpad-dk38",
    version,
    about = "Controller GUI + Discord Rich Presence for the Lichico DK-38AB-2 (ESLinker) walking pad"
)]
struct Cli {
    /// Run without a window: auto-connect, print metrics and publish Discord activity
    #[arg(long)]
    headless: bool,

    /// Bluetooth address (MAC) of the pad; disables name-prefix discovery
    #[arg(long, env = "WALKINGPAD_ADDR")]
    addr: Option<String>,

    /// Device name prefix to discover when --addr is unset
    #[arg(long, env = "WALKINGPAD_DEVICE", default_value = "ESLinker")]
    device: String,

    /// Discord application (client) ID for Rich Presence
    #[arg(long, env = "DISCORD_CLIENT_ID")]
    client_id: Option<String>,

    /// Disable Discord Rich Presence
    #[arg(long)]
    no_discord: bool,

    /// Explicit Discord IPC socket path (default: auto-discover discord-ipc-0..9)
    #[arg(long, env = "DISCORD_IPC_PATH")]
    ipc_path: Option<PathBuf>,

    /// Do not connect automatically at startup
    #[arg(long)]
    no_auto_connect: bool,

    /// One-shot control command (auto-connects, sends, exits): `start`, `pause`, `stop`, `speed=2.0` (mph)
    #[arg(long, env = "WALKINGPAD_COMMAND")]
    command: Option<String>,

    /// Explicit plugin directory (plugins are archived/disabled by default)
    #[arg(long, env = "WALKINGPAD_PLUGIN_DIR")]
    plugin_dir: Option<PathBuf>,

    /// Disable external plugins
    #[arg(long)]
    no_plugins: bool,

    /// Enable belt control in headless mode (GUI enables it by default)
    #[arg(long)]
    control: bool,

    /// Disable belt control (telemetry + Discord tracking only)
    #[arg(long, conflicts_with = "control")]
    no_control: bool,

    /// Initial GUI view: `dashboard`, `history` or `profiles`
    #[arg(long, default_value = "dashboard")]
    view: String,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("walkingpad_dk38=info")),
        )
        .init();

    let cli = Cli::parse();
    let selector = cli.addr.clone().unwrap_or_else(|| cli.device.clone());
    let client_id = cli
        .client_id
        .clone()
        .or_else(configured_client_id)
        .unwrap_or_else(|| DEFAULT_DISCORD_CLIENT_ID.to_string());

    let mut allow_control = if cli.no_control {
        false
    } else if cli.headless {
        cli.control
    } else {
        true
    };
    if cli.command.is_some() {
        allow_control = true;
    }
    let eager_control = cli.command.is_some();

    let state: SharedState = Arc::new(Mutex::new(PadState::default()));
    {
        let mut st = state.lock().unwrap();
        st.control_allowed = allow_control;
        st.discord.enabled = !cli.no_discord;
        st.discord.client_id = client_id;
        st.discord.ipc_path = cli.ipc_path.as_ref().map(|p| p.to_string_lossy().to_string());
        if let Some(addr) = &cli.addr {
            st.device.address = Some(addr.clone());
        }
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    {
        let store = profiles::ProfileStore::load_or_default();
        state.lock().unwrap().active_profile_id = store.active_id.clone();
    }

    // Only one process may own the pad's single BLE link. GUI acquires the
    // lock non-blocking (after stopping the headless service); headless waits
    // for the GUI to release it. The lock is declared before the resume guard
    // so it is still held when the headless service is started on GUI exit;
    // the service blocks on the lock until this process drops it.
    let gui_mode = !cli.headless && cli.command.is_none();
    let mut owner_lock: Option<File> = None;
    if gui_mode {
        let file = open_owner_lock()?;
        let took_over = take_over_headless_service();
        if acquire_owner_lock(&file, Some(Duration::from_secs(10))) {
            owner_lock = Some(file);
            if took_over {
                crate::state::push_event(
                    &state,
                    "Stopped headless tracker service to take over BLE; it resumes when the GUI closes",
                );
            }
        } else {
            tracing::warn!(
                "Another walkingpad-dk38 GUI or manual tracker already owns the pad; exiting"
            );
            return Ok(());
        }
    } else {
        match open_owner_lock() {
            Ok(file) => {
                if cli.headless {
                    tracing::info!("Waiting for another walkingpad-dk38 instance to release the pad");
                    if acquire_owner_lock(&file, None) {
                        owner_lock = Some(file);
                    }
                } else if acquire_owner_lock(&file, Some(Duration::from_secs(10))) {
                    owner_lock = Some(file);
                } else {
                    bail!("Another walkingpad-dk38 GUI or tracker owns the pad; stop it first");
                }
            }
            Err(e) => tracing::warn!("Could not open instance lock: {e:#}"),
        }
    }
    let _owner_lock = owner_lock;
    let _resume_headless = ResumeHeadlessGuard(gui_mode && _owner_lock.is_some());
    let (tx, rx) = unbounded_channel::<BleCommand>();
    rt.spawn(ble::run(
        state.clone(),
        rx,
        BleOptions {
            device: selector.clone(),
            auto_connect: !cli.no_auto_connect,
            allow_control,
            eager_control,
        },
    ));
    let _discord_thread = discord::spawn_thread(state.clone());
    let mut plugin_host = plugin_directory(&cli)
        .map(|dir| plugins::PluginHost::start(state.clone(), tx.clone(), dir));
    let history = if cli.command.is_none() {
        Some(history::spawn(&rt, state.clone()))
    } else {
        None
    };

    if let Some(command_text) = cli.command.clone() {
        let code = rt.block_on(async {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
            loop {
                {
                    let st = state.lock().unwrap();
                    if st.connection == ConnectionState::Connected
                        && st.control_probed
                        && st.last_notification.is_some()
                    {
                        break;
                    }
                }
                if tokio::time::Instant::now() >= deadline {
                    eprintln!("timed out waiting for the pad to connect");
                    return 1;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }

            let cmd = if command_text.trim().eq_ignore_ascii_case("speed=live") {
                // Send the speed the belt is already running at (no-op target).
                let live = state.lock().unwrap().data.speed_kmh();
                if live < 0.05 {
                    eprintln!("belt is stationary; refusing speed=live");
                    return 2;
                }
                ControlCommand::SetTargetSpeed(live)
            } else {
                match parse_command(&command_text) {
                    Ok(c) => c,
                    Err(e) => {
                        eprintln!("{e:#}");
                        return 2;
                    }
                }
            };
            let _ = tx.send(BleCommand::Control(cmd));
            tokio::time::sleep(Duration::from_secs(6)).await;

            let st = state.lock().unwrap();
            for line in st.events.iter().rev().take(12).collect::<Vec<_>>().into_iter().rev() {
                println!("{line}");
            }
            drop(st);
            0
        });
        if let Some(host) = plugin_host.as_mut() {
            host.stop();
        }
        shutdown_ble(&rt, &tx, &state);
        rt.shutdown_background();
        if code != 0 {
            std::process::exit(code);
        }
        return Ok(());
    }

    if cli.headless {
        println!("walkingpad-dk38 (headless): looking for `{selector}`");
        rt.block_on(async {
            tokio::select! {
                _ = shutdown_signal() => {}
                _ = async {
                    let mut tick = tokio::time::interval(Duration::from_secs(2));
                    loop {
                        tick.tick().await;
                        let st = state.lock().unwrap().clone();
                        match st.connection {
                            ConnectionState::Connected => {
                                let d = &st.data;
                                println!(
                                    "{:>5.1} mph | {:>5.2} mi | {} | {} kcal | discord: {}",
                                    units::kmh_to_mph(d.speed_kmh()),
                                    d.distance_miles(),
                                    d.elapsed_s.map(fmt_duration).unwrap_or_else(|| "--:--".into()),
                                    d.total_energy_kcal
                                        .map(|k| k.to_string())
                                        .unwrap_or_else(|| "—".into()),
                                    st.discord
                                        .last_activity
                                        .clone()
                                        .unwrap_or_else(|| "idle".into()),
                                );
                            }
                            other => {
                                println!("{}", other.label());
                            }
                        }
                    }
                } => {}
            }
        });
        if let Some(host) = plugin_host.as_mut() {
            host.stop();
        }
        if let Some(history) = history {
            history.stop_and_flush(&rt);
        }
        shutdown_ble(&rt, &tx, &state);
        rt.shutdown_background();
        return Ok(());
    }

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([980.0, 760.0])
            .with_min_inner_size([820.0, 620.0])
            .with_title("WalkingPad DK-38")
            .with_icon(std::sync::Arc::new(app_icon())),
        ..Default::default()
    };

    let ui_state = state.clone();
    let ui_tx = tx.clone();
    let ui_selector = selector.clone();
    let ui_view = cli.view.clone();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        eframe::run_native(
            "WalkingPad DK-38",
            native_options,
            Box::new(move |cc| {
                Ok(Box::new(ui::App::new(
                    cc,
                    ui_state.clone(),
                    ui_tx.clone(),
                    ui_selector.clone(),
                    &ui_view,
                )))
            }),
        )
    }));

    if let Some(host) = plugin_host.as_mut() {
        host.stop();
    }
    if let Some(history) = history {
        history.stop_and_flush(&rt);
    }
    shutdown_ble(&rt, &tx, &state);
    rt.shutdown_background();
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(anyhow::anyhow!("GUI error: {e}")),
        Err(_) => Err(anyhow::anyhow!("GUI panicked; headless tracker restored")),
    }
}

/// Restarts the headless service when this process exits, even on panic.
struct ResumeHeadlessGuard(bool);

impl Drop for ResumeHeadlessGuard {
    fn drop(&mut self) {
        if self.0 {
            resume_headless_service();
        }
    }
}

/// Resolves on Ctrl+C or SIGTERM (systemd stop).
async fn shutdown_signal() {
    let mut term = match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        Ok(sig) => sig,
        Err(_) => {
            let _ = tokio::signal::ctrl_c().await;
            return;
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

/// Ask the BLE task to disconnect and wait until BlueZ confirms the link is down.
fn shutdown_ble(
    rt: &tokio::runtime::Runtime,
    tx: &tokio::sync::mpsc::UnboundedSender<BleCommand>,
    state: &SharedState,
) {
    let _ = tx.send(BleCommand::Disconnect);
    rt.block_on(async {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        loop {
            if state.lock().unwrap().connection == ConnectionState::Disconnected {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
}

fn configured_client_id() -> Option<String> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    let path = base.join("walkingpad-dk38").join("discord-client-id");
    let raw = std::fs::read_to_string(&path).ok()?;
    let id = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))?
        .to_string();
    if id.chars().all(|c| c.is_ascii_digit()) && (17..=20).contains(&id.len()) {
        Some(id)
    } else {
        tracing::warn!("Ignoring invalid Discord client ID in {}", path.display());
        None
    }
}

fn plugin_directory(cli: &Cli) -> Option<PathBuf> {
    if cli.no_plugins {
        return None;
    }
    // Plugins are archived for now; only an explicit --plugin-dir enables them.
    cli.plugin_dir.clone()
}

fn run_systemctl(args: &[&str]) -> bool {
    Command::new("systemctl")
        .args(["--user"])
        .args(args)
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn owner_lock_path() -> PathBuf {
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        PathBuf::from(runtime).join("walkingpad-dk38.lock")
    } else {
        std::env::temp_dir().join(format!("walkingpad-dk38-{}.lock", unsafe { libc::getuid() }))
    }
}

fn open_owner_lock() -> Result<File> {
    let path = owner_lock_path();
    OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))
}

/// Try to take the exclusive owner lock. `wait = None` blocks until available;
/// `Some(timeout)` returns false if another instance still owns it at timeout.
fn acquire_owner_lock(file: &File, wait: Option<Duration>) -> bool {
    let started = Instant::now();
    loop {
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return true;
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        if let Some(timeout) = wait {
            if started.elapsed() >= timeout {
                return false;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The headless user service owns the pad's single BLE link. When the GUI
/// starts while it is active, stop it so the GUI can connect, and remember to
/// start it again after the GUI exits.
fn take_over_headless_service() -> bool {
    if !run_systemctl(&["is-active", "--quiet", "walkingpad-dk38.service"]) {
        return false;
    }
    if run_systemctl(&["stop", "walkingpad-dk38.service"]) {
        tracing::info!(
            "Stopped headless walkingpad-dk38.service to take over BLE; it resumes when the GUI closes"
        );
        true
    } else {
        tracing::warn!("Could not stop headless walkingpad-dk38.service; GUI may not connect");
        false
    }
}

fn resume_headless_service() {
    if run_systemctl(&["start", "walkingpad-dk38.service"]) {
        tracing::info!("Started headless walkingpad-dk38.service again after GUI exit");
    } else {
        tracing::warn!("Could not restart headless walkingpad-dk38.service after GUI exit");
    }
}

fn parse_command(text: &str) -> Result<ControlCommand> {
    let t = text.trim().to_lowercase();
    if t == "start" || t == "resume" {
        Ok(ControlCommand::StartOrResume)
    } else if t == "pause" {
        Ok(ControlCommand::Pause)
    } else if t == "stop" {
        Ok(ControlCommand::Stop)
    } else if let Some(rest) = t.strip_prefix("speed=") {
        let mph: f64 = rest.trim().parse().with_context(|| format!("bad speed `{rest}`"))?;
        Ok(ControlCommand::SetTargetSpeed(units::mph_to_kmh(mph)))
    } else {
        bail!("unknown command `{text}` (use start, pause, stop, speed=<mph>)")
    }
}

fn app_icon() -> egui::IconData {
    let img = image::load_from_memory(include_bytes!("../assets/icon.png"))
        .expect("decode app icon")
        .to_rgba8();
    let (width, height) = img.dimensions();
    egui::IconData {
        rgba: img.into_vec(),
        width,
        height,
    }
}

fn fmt_duration(secs: u16) -> String {
    let s = secs as u32;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}
