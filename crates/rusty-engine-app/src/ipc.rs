//! Lightweight loopback IPC between the tray daemon and the short-lived `--editor` child process.
//! Running the `egui` editor in a dedicated child process guarantees:
//! 1. Unlimited open/close cycles (never hits `winit`'s single-`EventLoop`-per-process restriction).
//! 2. 100% of OpenGL/GPU driver and GUI memory is reclaimed by Windows immediately when closed to tray.
//! 3. System Tray menus, `SingleInstanceGuard` events, and Floating Pill updates are never blocked.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rusty_engine_core::models::{AppConfig, MetricType, SensorInfo};
use rusty_engine_core::peripherals::PeripheralState;
use rusty_engine_core::updater::{InstallMode, UpdateStatus};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcEnvelope {
    pub token: String,
    pub command: IpcCommand,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcCommand {
    GetState,
    SaveConfig {
        config: Box<AppConfig>,
        reset_pill_position: bool,
    },
    NextScreen,
    PrevScreen,
    /// Shows one screen without rotation until it gets `None` or the editor closes.
    PinScreen(Option<String>),
    TogglePause,
    TriggerTestAlert,
    ReloadPawnIoDriver,
    GetDiagnosticReport,
    CheckForUpdates,
    DownloadAndInstallUpdate,
    CancelUpdateDownload,
    SkipUpdateVersion(String),
    DismissUpdateError,
    RequestQuit,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditorSnapshot {
    pub config: AppConfig,
    pub config_rev: u64,
    /// Why the last attempt to write the settings file failed.
    pub config_save_error: Option<String>,
    pub peripherals: Vec<PeripheralState>,
    pub gamesense_state: String,
    pub gamesense_error: Option<String>,
    pub oled_width: usize,
    pub oled_height: usize,
    pub oled_packed_bytes: Vec<u8>,
    pub active_screen_name: String,
    pub device_display_name: String,
    pub seconds_remaining: f64,
    pub is_paused: bool,
    pub cpu_temp_c: Option<f32>,
    pub gpu_temp_c: Option<f32>,
    pub gpu_devices: Vec<String>,
    pub network_interfaces: Vec<String>,
    pub storage_drives: Vec<String>,
    pub all_sensors: Vec<SensorInfo>,
    /// Metrics without a reading on this PC.
    pub missing_metrics: Vec<MetricType>,
    pub is_laptop: bool,
    pub is_admin: bool,
    pub pawnio_installed: bool,
    pub pawnio_bundled: bool,
    pub daemon_quitting: bool,
    pub focus_requested: bool,
    pub app_version: String,
    pub install_mode: InstallMode,
    pub update_status: UpdateStatus,
    pub release_signing_enforced: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcResponse {
    State(Box<EditorSnapshot>),
    Saved { config_rev: u64 },
    Ok,
    DiagnosticReport(String),
    Error(String),
}

#[derive(Clone)]
pub struct IpcClient {
    addr: SocketAddr,
    token: String,
}

impl IpcClient {
    pub fn new(port: u16, token: String) -> Self {
        Self {
            addr: SocketAddr::from(([127, 0, 0, 1], port)),
            token,
        }
    }

    pub fn call(&self, command: IpcCommand) -> Result<IpcResponse, String> {
        let mut stream = TcpStream::connect_timeout(&self.addr, Duration::from_millis(600))
            .map_err(|e| e.to_string())?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

        let env = IpcEnvelope {
            token: self.token.clone(),
            command,
        };
        let mut payload = serde_json::to_string(&env).map_err(|e| e.to_string())?;
        payload.push('\n');
        stream
            .write_all(payload.as_bytes())
            .map_err(|e| e.to_string())?;
        stream.flush().map_err(|e| e.to_string())?;

        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).map_err(|e| e.to_string())?;
        serde_json::from_str(&line).map_err(|e| e.to_string())
    }
}

pub struct IpcServerHandle {
    pub port: u16,
    pub token: String,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl IpcServerHandle {
    pub fn spawn<F>(running: Arc<AtomicBool>, handler: F) -> std::io::Result<Self>
    where
        F: Fn(IpcCommand) -> IpcResponse + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let token = uuid::Uuid::new_v4().simple().to_string();
        let expected_token = token.clone();
        let handler = Arc::new(handler);

        let thread = std::thread::Builder::new()
            .name("rusty-ipc-server".to_string())
            .spawn(move || {
                const MAX_IPC_LINE_BYTES: u64 = 2 * 1024 * 1024;
                while running.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                            let line = read_bounded_line(
                                &stream,
                                MAX_IPC_LINE_BYTES,
                                Duration::from_secs(2),
                            );
                            let Some(line) = line else {
                                continue;
                            };
                            let resp = match serde_json::from_str::<IpcEnvelope>(&line) {
                                Ok(env) if env.token == expected_token => handler(env.command),
                                Ok(_) => IpcResponse::Error("unauthorized".to_string()),
                                Err(e) => IpcResponse::Error(e.to_string()),
                            };
                            if let Ok(mut json) = serde_json::to_string(&resp) {
                                json.push('\n');
                                let _ = stream.write_all(json.as_bytes());
                                let _ = stream.flush();
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(25));
                        }
                        Err(_) => {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            })?;

        Ok(Self {
            port,
            token,
            thread: Some(thread),
        })
    }

    pub fn join(mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn read_bounded_line(stream: &TcpStream, max_bytes: u64, deadline_dur: Duration) -> Option<String> {
    use std::io::Read;
    let deadline = std::time::Instant::now() + deadline_dur;
    let mut reader = BufReader::new(stream.take(max_bytes));
    let mut buf = Vec::with_capacity(256);
    loop {
        if std::time::Instant::now() >= deadline {
            return None;
        }
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => return None,
            Ok(_) => {
                if buf.ends_with(b"\n") {
                    return String::from_utf8(buf).ok();
                }
                if buf.len() as u64 >= max_bytes {
                    return None;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if std::time::Instant::now() >= deadline {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
}
