//! On-demand `egui` / `eframe` desktop editor for RustyEngine.
//! Runs as a short-lived child process (`RustyEngine.exe --editor`) talking to the tray daemon
//! over authenticated loopback IPC so closing to tray frees 100% of GPU/GUI RAM and reopening works indefinitely.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, ColorImage, RichText, TextureHandle, TextureOptions};
use rusty_engine_core::config::{ConfigPresets, ConfigService};
use rusty_engine_core::localization::{AppLanguage, Localizer};
use rusty_engine_core::models::{
    AppConfig, LayoutTemplate, MetricCatalog, MetricType, NetworkSpeedUnit, OledDeviceSpec,
    OledRenderMode, PillOrientation, PillTheme, ScreenConfig, SparklineStyle, TemperatureUnit,
    WidgetSlotConfig, localize_screen_names,
};
use rusty_engine_core::peripherals::{DeviceStatus, PeripheralKind, PeripheralState};
use rusty_engine_core::updater::{InstallMode, UpdateStatus};

use crate::ipc::{EditorSnapshot, IpcClient, IpcCommand, IpcResponse};
use crate::pill_renderer::PillRenderer;
use crate::windows_sys::{self, PawnIoSetupResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Screens,
    PillWidget,
    Peripherals,
    Alerts,
    Sensors,
    Settings,
}

pub(crate) fn create_app_icon_rgba() -> (Vec<u8>, u32, u32) {
    let size = 32usize;
    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let idx = (y * size + x) * 4;
            let border = x < 2 || x >= size - 2 || y < 4 || y >= size - 4;
            let bar = ((17..24).contains(&y) && (6..10).contains(&x))
                || ((12..24).contains(&y) && (12..16).contains(&x))
                || ((15..24).contains(&y) && (18..22).contains(&x))
                || ((9..24).contains(&y) && (24..27).contains(&x));
            let px = if border {
                [255, 90, 31, 255]
            } else if bar {
                [255, 255, 255, 255]
            } else if y >= 4 && y < size - 4 {
                [18, 22, 30, 255]
            } else {
                [0, 0, 0, 0]
            };
            rgba[idx..idx + 4].copy_from_slice(&px);
        }
    }
    (rgba, size as u32, size as u32)
}

pub fn run_editor_client(port: u16, token: String) {
    let client = IpcClient::new(port, token);
    let initial = match client.call(IpcCommand::GetState) {
        Ok(IpcResponse::State(snap)) => *snap,
        _ => return,
    };
    Localizer::set_language_opt(initial.config.language.as_deref());

    let (icon_rgba, icon_w, icon_h) = create_app_icon_rgba();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("RustyEngine")
            .with_icon(Arc::new(egui::IconData {
                rgba: icon_rgba,
                width: icon_w,
                height: icon_h,
            }))
            .with_inner_size([1040.0, 680.0])
            .with_min_inner_size([840.0, 560.0]),
        ..Default::default()
    };

    let app = RustyEditorApp::new(client, initial);
    let _ = eframe::run_native(
        "RustyEngine",
        options,
        Box::new(move |cc| {
            apply_steelseries_dark_theme(&cc.egui_ctx);
            let mut app = app;
            app.start_ipc_worker(cc.egui_ctx.clone());
            Ok(Box::new(app))
        }),
    );
}

enum EditorWorkerMsg {
    SaveConfig {
        config: Box<AppConfig>,
        reset_pill_position: bool,
    },
    Command(IpcCommand),
    Shutdown {
        quit_daemon: bool,
    },
}

/// Bounded O(1) state shared between the single serialized IPC worker and the UI thread.
/// One-shot flags (`focus_requested`, `daemon_quitting`) are OR-accumulated so they are never lost
/// even if multiple polls arrive while the window is minimized or a modal dialog is open.
struct SharedEditorState {
    latest: Option<Box<EditorSnapshot>>,
    focus_requested: bool,
    daemon_quitting: bool,
    daemon_gone: bool,
    diagnostic_report: Option<String>,
    last_saved_rev: u64,
    pending_save_count: u64,
}

/// Runs ALL editor <-> daemon IPC (both periodic `GetState` polling and outbound mutations)
/// on a single serialized background thread.
/// - UI thread never blocks on TCP/JSON or disk I/O (zero slider stutter).
/// - `SaveConfig` bursts are debounced (150 ms) and flushed before commands or shutdown.
/// - Strict serialization + `config_rev` prevents stale polls from reverting user edits.
fn spawn_ipc_worker(
    client: IpcClient,
    ctx: egui::Context,
    shared: Arc<Mutex<SharedEditorState>>,
) -> (Sender<EditorWorkerMsg>, JoinHandle<()>) {
    let (tx, rx) = mpsc::channel::<EditorWorkerMsg>();
    let handle = std::thread::Builder::new()
        .name("rusty-editor-ipc".to_string())
        .spawn(move || {
            const POLL_INTERVAL: Duration = Duration::from_millis(400);
            const SAVE_DEBOUNCE: Duration = Duration::from_millis(150);

            let mut failures = 0u32;
            let mut next_poll = Instant::now() + POLL_INTERVAL;
            let mut pending_save: Option<(Box<AppConfig>, bool, u64, Instant)> = None;

            let do_poll = |failures: &mut u32| -> bool {
                match client.call(IpcCommand::GetState) {
                    Ok(IpcResponse::State(snap)) => {
                        *failures = 0;
                        if let Ok(mut st) = shared.lock() {
                            st.focus_requested |= snap.focus_requested;
                            st.daemon_quitting |= snap.daemon_quitting;
                            st.latest = Some(snap);
                        }
                        ctx.request_repaint();
                        true
                    }
                    Ok(_) => true,
                    Err(_) => {
                        *failures += 1;
                        if *failures >= 3 {
                            if let Ok(mut st) = shared.lock() {
                                st.daemon_gone = true;
                            }
                            ctx.request_repaint();
                            return false;
                        }
                        true
                    }
                }
            };

            let flush_save = |pending: &mut Option<(Box<AppConfig>, bool, u64, Instant)>| {
                if let Some((cfg, reset, count, _)) = pending.take() {
                    let resp = client.call(IpcCommand::SaveConfig {
                        config: cfg,
                        reset_pill_position: reset,
                    });
                    if let Ok(mut st) = shared.lock() {
                        st.pending_save_count = st.pending_save_count.saturating_sub(count);
                        if let Ok(IpcResponse::Saved { config_rev }) = resp {
                            st.last_saved_rev = st.last_saved_rev.max(config_rev);
                        }
                    }
                }
            };

            loop {
                let now = Instant::now();
                let mut wait = next_poll.saturating_duration_since(now);
                if let Some((_, _, _, due)) = &pending_save {
                    wait = wait.min(due.saturating_duration_since(now));
                }

                match rx.recv_timeout(wait) {
                    Ok(EditorWorkerMsg::SaveConfig {
                        config,
                        reset_pill_position,
                    }) => {
                        if reset_pill_position {
                            let prev_count = pending_save.as_ref().map(|p| p.2).unwrap_or(0);
                            pending_save = Some((config, true, prev_count + 1, Instant::now()));
                            flush_save(&mut pending_save);
                            if !do_poll(&mut failures) {
                                break;
                            }
                            next_poll = Instant::now() + POLL_INTERVAL;
                        } else {
                            let (prev_reset, prev_count) = pending_save
                                .as_ref()
                                .map(|p| (p.1, p.2))
                                .unwrap_or((false, 0));
                            pending_save = Some((
                                config,
                                prev_reset,
                                prev_count + 1,
                                Instant::now() + SAVE_DEBOUNCE,
                            ));
                        }
                    }
                    Ok(EditorWorkerMsg::Command(cmd)) => {
                        flush_save(&mut pending_save);
                        if let Ok(IpcResponse::DiagnosticReport(report)) = client.call(cmd)
                            && let Ok(mut st) = shared.lock()
                        {
                            st.diagnostic_report = Some(report);
                        }
                        if !do_poll(&mut failures) {
                            break;
                        }
                        next_poll = Instant::now() + POLL_INTERVAL;
                    }
                    Ok(EditorWorkerMsg::Shutdown { quit_daemon }) => {
                        flush_save(&mut pending_save);
                        if quit_daemon {
                            let _ = client.call(IpcCommand::RequestQuit);
                        }
                        break;
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        let now = Instant::now();
                        let flushed = if let Some((_, _, _, due)) = &pending_save
                            && now >= *due
                        {
                            flush_save(&mut pending_save);
                            true
                        } else {
                            false
                        };
                        if flushed || now >= next_poll {
                            if !do_poll(&mut failures) {
                                break;
                            }
                            next_poll = Instant::now() + POLL_INTERVAL;
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        flush_save(&mut pending_save);
                        break;
                    }
                }
            }
        })
        .expect("spawn editor IPC worker");
    (tx, handle)
}

struct RustyEditorApp {
    client: IpcClient,
    config_service: ConfigService,
    snapshot: EditorSnapshot,
    cfg: AppConfig,
    last_applied_config_rev: u64,
    shared: Arc<Mutex<SharedEditorState>>,
    ipc_tx: Option<Sender<EditorWorkerMsg>>,
    ipc_handle: Option<JoinHandle<()>>,
    tab: ActiveTab,
    selected_screen_idx: usize,
    sensor_filter: String,
    oled_texture: Option<TextureHandle>,
    last_oled_dims: (usize, usize),
    last_oled_bytes: Vec<u8>,
    pill_texture: Option<TextureHandle>,
    pill_renderer: PillRenderer,
    status_toast: Option<String>,
    pawnio_rx: Option<Receiver<PawnIoSetupResult>>,
    quit_daemon_on_exit: bool,
    show_release_notes: bool,
}

impl RustyEditorApp {
    fn new(client: IpcClient, snapshot: EditorSnapshot) -> Self {
        let cfg = snapshot.config.clone();
        let initial_rev = snapshot.config_rev;
        let shared = Arc::new(Mutex::new(SharedEditorState {
            latest: None,
            focus_requested: false,
            daemon_quitting: false,
            daemon_gone: false,
            diagnostic_report: None,
            last_saved_rev: initial_rev,
            pending_save_count: 0,
        }));
        Self {
            client,
            config_service: ConfigService::new(None),
            snapshot,
            cfg,
            last_applied_config_rev: initial_rev,
            shared,
            ipc_tx: None,
            ipc_handle: None,
            tab: ActiveTab::Screens,
            selected_screen_idx: 0,
            sensor_filter: String::new(),
            oled_texture: None,
            last_oled_dims: (0, 0),
            last_oled_bytes: Vec::new(),
            pill_texture: None,
            pill_renderer: PillRenderer::new(),
            status_toast: None,
            pawnio_rx: None,
            quit_daemon_on_exit: false,
            show_release_notes: false,
        }
    }

    fn start_ipc_worker(&mut self, ctx: egui::Context) {
        let (tx, handle) = spawn_ipc_worker(self.client.clone(), ctx, Arc::clone(&self.shared));
        self.ipc_tx = Some(tx);
        self.ipc_handle = Some(handle);
    }

    fn send_command(&self, cmd: IpcCommand) {
        if let Some(tx) = &self.ipc_tx {
            let _ = tx.send(EditorWorkerMsg::Command(cmd));
        }
    }

    fn save_config(&mut self, reset_pill_position: bool) {
        ConfigService::normalize(&mut self.cfg);
        if let Some(tx) = &self.ipc_tx {
            if let Ok(mut st) = self.shared.lock() {
                st.pending_save_count += 1;
            }
            let _ = tx.send(EditorWorkerMsg::SaveConfig {
                config: Box::new(self.cfg.clone()),
                reset_pill_position,
            });
        }
    }

    fn apply_polled_state(&mut self, ctx: &egui::Context) {
        let (latest, focus_req, quitting, gone, diag, pending_saves, last_saved_rev) = {
            let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let focus = std::mem::take(&mut st.focus_requested);
            let quit = st.daemon_quitting;
            let gone = st.daemon_gone;
            let diag = st.diagnostic_report.take();
            let latest = st.latest.take();
            (
                latest,
                focus,
                quit,
                gone,
                diag,
                st.pending_save_count,
                st.last_saved_rev,
            )
        };

        if let Some(report) = diag {
            ctx.copy_text(report);
            self.status_toast = Some(Localizer::get("Toast_DiagCopied"));
        }
        if gone || quitting {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if focus_req {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        let Some(snap) = latest else { return };
        // Always sync daemon-owned updater cache timestamps / ETag / skipped version.
        self.cfg.updater.last_checked_utc = snap.config.updater.last_checked_utc.clone();
        self.cfg.updater.last_etag = snap.config.updater.last_etag.clone();
        self.cfg.updater.skipped_version = snap.config.updater.skipped_version.clone();
        // Sync externally mutated pill flags (from tray / pill drag) ONLY when no local save is in flight
        // and the daemon revision strictly advanced past what we last applied / saved.
        if pending_saves == 0
            && snap.config_rev >= last_saved_rev
            && snap.config_rev > self.last_applied_config_rev
        {
            self.cfg.pill_widget.enabled = snap.config.pill_widget.enabled;
            self.cfg.pill_widget.lock_position = snap.config.pill_widget.lock_position;
            self.cfg.pill_widget.click_through = snap.config.pill_widget.click_through;
            self.cfg.pill_widget.pos_x = snap.config.pill_widget.pos_x;
            self.cfg.pill_widget.pos_y = snap.config.pill_widget.pos_y;
            self.last_applied_config_rev = snap.config_rev;
        }
        self.snapshot = *snap;
    }
}

impl Drop for RustyEditorApp {
    fn drop(&mut self) {
        let quit_daemon = self.quit_daemon_on_exit || !self.cfg.minimize_to_tray_on_close;
        if let Some(tx) = self.ipc_tx.take() {
            let _ = tx.send(EditorWorkerMsg::Shutdown { quit_daemon });
        }
        if let Some(handle) = self.ipc_handle.take() {
            let _ = handle.join();
        }
    }
}

impl eframe::App for RustyEditorApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.apply_polled_state(ctx);

        // Check async PawnIO installer worker completion without blocking UI
        if let Some(rx) = &self.pawnio_rx
            && let Ok(res) = rx.try_recv()
        {
            self.pawnio_rx = None;
            match res {
                PawnIoSetupResult::Installed => {
                    self.send_command(IpcCommand::ReloadPawnIoDriver);
                    self.snapshot.pawnio_installed = true;
                    self.status_toast = Some(Localizer::get("Toast_PawnIoInstalled"));
                }
                PawnIoSetupResult::RestartRequired => {
                    self.snapshot.pawnio_installed = true;
                    self.status_toast = Some(Localizer::get("Toast_PawnIoRestart"));
                }
                PawnIoSetupResult::NotInstalled => {
                    self.status_toast = Some(Localizer::get("Toast_PawnIoCancelled"));
                }
            }
        }

        let mut cfg_dirty = false;
        let mut reset_pill_pos = false;

        // Top bar: brand, GameSense status, live OLED preview & playback controls
        egui::TopBottomPanel::top("top_header").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("RustyEngine")
                        .size(20.0)
                        .strong()
                        .color(Color32::from_rgb(255, 90, 31)),
                );
                ui.separator();

                let (dot_color, label) = match self.snapshot.gamesense_state.as_str() {
                    "Connected" => (
                        Color32::from_rgb(76, 217, 130),
                        Localizer::format(
                            "Connection_Connected",
                            &[&self.snapshot.device_display_name],
                        ),
                    ),
                    "Connecting" => (
                        Color32::from_rgb(255, 193, 7),
                        Localizer::get("Connection_Connecting"),
                    ),
                    "Error" => (
                        Color32::from_rgb(245, 86, 86),
                        Localizer::format(
                            "Connection_Error",
                            &[self
                                .snapshot
                                .gamesense_error
                                .as_deref()
                                .unwrap_or(&Localizer::get("Connection_UnknownError"))],
                        ),
                    ),
                    _ => (Color32::GRAY, Localizer::get("Connection_Disconnected")),
                };
                let (dot_rect, _) =
                    ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter()
                    .circle_filled(dot_rect.center(), 4.5, dot_color);
                ui.colored_label(dot_color, label);

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("⏭").clicked() {
                        self.send_command(IpcCommand::NextScreen);
                    }
                    if ui
                        .button(if self.snapshot.is_paused {
                            "▶"
                        } else {
                            "⏸"
                        })
                        .clicked()
                    {
                        self.send_command(IpcCommand::TogglePause);
                    }
                    if ui.button("⏮").clicked() {
                        self.send_command(IpcCommand::PrevScreen);
                    }
                });
            });

            // Optional In-App Update banner (shown when a newer version is available or actively updating)
            let upd_status_banner = self.snapshot.update_status.clone();
            match &upd_status_banner {
                UpdateStatus::Available(rel) => {
                    ui.add_space(4.0);
                    egui::Frame::group(ui.style())
                        .fill(Color32::from_rgb(24, 38, 52))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.colored_label(
                                    Color32::from_rgb(100, 210, 255),
                                    Localizer::format("Updater_AvailableBanner", &[&rel.version]),
                                );
                                if ui.button(Localizer::get("Updater_UpdateNow")).clicked() {
                                    self.send_command(IpcCommand::DownloadAndInstallUpdate);
                                }
                                if !rel.release_notes.is_empty()
                                    && ui.button(Localizer::get("Updater_ReleaseNotes")).clicked()
                                {
                                    self.show_release_notes = !self.show_release_notes;
                                }
                                if ui.button(Localizer::get("Updater_OpenGitHub")).clicked() {
                                    windows_sys::open_url(&rel.html_url);
                                }
                                if ui.button(Localizer::get("Updater_SkipVersion")).clicked() {
                                    self.show_release_notes = false;
                                    self.send_command(IpcCommand::SkipUpdateVersion(
                                        rel.version.clone(),
                                    ));
                                }
                            });
                            if self.show_release_notes && !rel.release_notes.is_empty() {
                                ui.add_space(4.0);
                                egui::ScrollArea::vertical()
                                    .id_salt("banner_release_notes")
                                    .max_height(110.0)
                                    .show(ui, |ui| {
                                        ui.label(&rel.release_notes);
                                    });
                            }
                        });
                }
                UpdateStatus::Downloading {
                    version,
                    downloaded_bytes,
                    total_bytes,
                } => {
                    ui.add_space(4.0);
                    egui::Frame::group(ui.style())
                        .fill(Color32::from_rgb(24, 38, 52))
                        .show(ui, |ui| {
                            let dl_mb = format!("{:.1}", *downloaded_bytes as f64 / 1_048_576.0);
                            let tot_mb = format!("{:.1}", *total_bytes as f64 / 1_048_576.0);
                            let frac = if *total_bytes > 0 {
                                (*downloaded_bytes as f32 / *total_bytes as f32).clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                            let pct = format!("{:.0}", frac * 100.0);
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::ProgressBar::new(frac)
                                        .text(Localizer::format(
                                            "Updater_Downloading",
                                            &[version, &dl_mb, &tot_mb, &pct],
                                        ))
                                        .desired_width(420.0),
                                );
                                if ui.button(Localizer::get("Updater_Cancel")).clicked() {
                                    self.send_command(IpcCommand::CancelUpdateDownload);
                                }
                            });
                        });
                }
                UpdateStatus::Verifying { version } => {
                    ui.add_space(4.0);
                    egui::Frame::group(ui.style())
                        .fill(Color32::from_rgb(24, 38, 52))
                        .show(ui, |ui| {
                            let key = if self.snapshot.release_signing_enforced {
                                "Updater_VerifyingSigned"
                            } else {
                                "Updater_VerifyingSha256"
                            };
                            ui.label(Localizer::format(key, &[version]));
                        });
                }
                UpdateStatus::LaunchingInstaller { version } => {
                    ui.add_space(4.0);
                    egui::Frame::group(ui.style())
                        .fill(Color32::from_rgb(24, 48, 34))
                        .show(ui, |ui| {
                            ui.label(Localizer::format("Updater_Launching", &[version]));
                        });
                }
                UpdateStatus::Error(err) => {
                    ui.add_space(4.0);
                    egui::Frame::group(ui.style())
                        .fill(Color32::from_rgb(56, 24, 24))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.colored_label(
                                    Color32::from_rgb(255, 130, 130),
                                    Localizer::format("Updater_Error", &[err]),
                                );
                                if ui.button(Localizer::get("Updater_Retry")).clicked() {
                                    self.send_command(IpcCommand::CheckForUpdates);
                                }
                                if ui.button(Localizer::get("Updater_Dismiss")).clicked() {
                                    self.send_command(IpcCommand::DismissUpdateError);
                                }
                            });
                        });
                }
                _ => {}
            }

            // Optional PawnIO / Administrator banner
            if !self.snapshot.pawnio_installed || !self.snapshot.is_admin {
                ui.add_space(4.0);
                egui::Frame::group(ui.style())
                    .fill(Color32::from_rgb(45, 32, 22))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            if !self.snapshot.pawnio_installed {
                                ui.strong(Localizer::get("Driver_WarningTitle"));
                                ui.label(Localizer::get("Driver_WarningText"));
                                if self.snapshot.pawnio_bundled {
                                    let busy = self.pawnio_rx.is_some();
                                    if ui
                                        .add_enabled(
                                            !busy,
                                            egui::Button::new(if busy {
                                                Localizer::get("Ui_InstallingPawnIo")
                                            } else {
                                                Localizer::get("Driver_Install")
                                            }),
                                        )
                                        .clicked()
                                    {
                                        let (tx, rx) = mpsc::channel();
                                        self.pawnio_rx = Some(rx);
                                        let repaint_ctx = ctx.clone();
                                        std::thread::spawn(move || {
                                            let res = windows_sys::run_pawnio_setup();
                                            let _ = tx.send(res);
                                            repaint_ctx.request_repaint();
                                        });
                                    }
                                } else if ui.button(Localizer::get("Driver_OpenSite")).clicked() {
                                    windows_sys::open_url(windows_sys::PAWNIO_WEBSITE);
                                }
                            } else if !self.snapshot.is_admin {
                                ui.strong(Localizer::get("Admin_WarningTitle"));
                                ui.label(Localizer::get("Admin_WarningText"));
                                if ui.button(Localizer::get("Admin_Restart")).clicked()
                                    && windows_sys::restart_as_administrator()
                                {
                                    self.quit_daemon_on_exit = true;
                                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                }
                            }
                        });
                    });
            }

            // Live 1:1 OLED Preview (uploads GPU texture only when packed pixels change)
            if self.snapshot.oled_width > 0 && self.snapshot.oled_height > 0 {
                ui.add_space(6.0);
                let dims = (self.snapshot.oled_width, self.snapshot.oled_height);
                let oled_changed = self.oled_texture.is_none()
                    || self.last_oled_dims != dims
                    || self.last_oled_bytes != self.snapshot.oled_packed_bytes;
                if oled_changed {
                    let rgba = unpack_oled_bitmap_to_rgba(
                        self.snapshot.oled_width,
                        self.snapshot.oled_height,
                        &self.snapshot.oled_packed_bytes,
                    );
                    let img = ColorImage::from_rgba_unmultiplied(
                        [self.snapshot.oled_width, self.snapshot.oled_height],
                        &rgba,
                    );
                    let tex = self.oled_texture.get_or_insert_with(|| {
                        ctx.load_texture("oled_preview", img.clone(), TextureOptions::NEAREST)
                    });
                    tex.set(img, TextureOptions::NEAREST);
                    self.last_oled_dims = dims;
                    self.last_oled_bytes = self.snapshot.oled_packed_bytes.clone();
                }
                let tex = self.oled_texture.as_ref().expect("oled texture created");

                ui.horizontal(|ui| {
                    egui::Frame::group(ui.style())
                        .fill(Color32::BLACK)
                        .stroke(egui::Stroke::new(1.5_f32, Color32::from_rgb(255, 90, 31)))
                        .show(ui, |ui| {
                            let sz = egui::vec2(
                                self.snapshot.oled_width as f32 * 2.5,
                                self.snapshot.oled_height as f32 * 2.5,
                            );
                            ui.image((tex.id(), sz));
                        });
                    ui.vertical(|ui| {
                        ui.label(RichText::new(&self.snapshot.active_screen_name).strong());
                        let sec_unit = Localizer::get("Unit_Seconds");
                        ui.label(format!(
                            "{} | {:.0}{sec_unit}",
                            self.snapshot.device_display_name, self.snapshot.seconds_remaining
                        ));
                        if let Some(toast) = &self.status_toast {
                            ui.colored_label(Color32::from_rgb(76, 217, 130), toast);
                        }
                    });
                });
            }

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.selectable_value(
                    &mut self.tab,
                    ActiveTab::Screens,
                    Localizer::get("Tab_Screens"),
                );
                ui.selectable_value(
                    &mut self.tab,
                    ActiveTab::PillWidget,
                    Localizer::get("Tab_PillWidget"),
                );
                ui.selectable_value(
                    &mut self.tab,
                    ActiveTab::Peripherals,
                    Localizer::get("Tab_Peripherals"),
                );
                ui.selectable_value(
                    &mut self.tab,
                    ActiveTab::Alerts,
                    Localizer::get("Tab_Alerts"),
                );
                ui.selectable_value(
                    &mut self.tab,
                    ActiveTab::Sensors,
                    Localizer::get("Tab_Sensors"),
                );
                ui.selectable_value(
                    &mut self.tab,
                    ActiveTab::Settings,
                    Localizer::get("Tab_Settings"),
                );
            });
            ui.add_space(4.0);
        });

        let mut cfg = self.cfg.clone();
        let peripherals = self.snapshot.peripherals.clone();
        let gpu_devices = self.snapshot.gpu_devices.clone();
        let all_sensors = self.snapshot.all_sensors.clone();
        let cpu_temp_c = self.snapshot.cpu_temp_c;
        let gpu_temp_c = self.snapshot.gpu_temp_c;

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| match self.tab {
                ActiveTab::Screens => {
                    self.render_screens_tab(ui, &mut cfg, &mut cfg_dirty);
                }
                ActiveTab::PillWidget => {
                    self.render_pill_tab(
                        ctx,
                        ui,
                        &mut cfg,
                        &peripherals,
                        &mut cfg_dirty,
                        &mut reset_pill_pos,
                    );
                }
                ActiveTab::Peripherals => {
                    self.render_peripherals_tab(ui, &mut cfg, &peripherals, &mut cfg_dirty);
                }
                ActiveTab::Alerts => {
                    self.render_alerts_tab(ui, &mut cfg, cpu_temp_c, gpu_temp_c, &mut cfg_dirty);
                }
                ActiveTab::Sensors => {
                    self.render_sensors_tab(ui, &all_sensors);
                }
                ActiveTab::Settings => {
                    self.render_settings_tab(ui, &mut cfg, &gpu_devices, &mut cfg_dirty);
                }
            });
        });

        if cfg_dirty {
            self.cfg = cfg;
            self.save_config(reset_pill_pos);
        }
    }
}

fn unpack_oled_bitmap_to_rgba(width: usize, height: usize, packed: &[u8]) -> Vec<u8> {
    let total = width * height;
    let mut rgba = vec![0u8; total * 4];
    for i in 0..total {
        let byte = packed.get(i / 8).copied().unwrap_or(0);
        let on = (byte & (1 << (7 - (i % 8)))) != 0;
        let col = if on {
            [255, 255, 255, 255]
        } else {
            [10, 13, 18, 255]
        };
        rgba[i * 4..i * 4 + 4].copy_from_slice(&col);
    }
    rgba
}

impl RustyEditorApp {
    fn render_screens_tab(&mut self, ui: &mut egui::Ui, cfg: &mut AppConfig, dirty: &mut bool) {
        ui.horizontal(|ui| {
            if ui.button(Localizer::get("Ui_AddScreen")).clicked() {
                cfg.screens.push(ScreenConfig {
                    id: uuid::Uuid::new_v4().simple().to_string(),
                    name: Localizer::get("Screen_New"),
                    name_key: None,
                    enabled: true,
                    duration_seconds: 5,
                    layout: LayoutTemplate::TwoLines,
                    show_icons: true,
                    show_dividers: true,
                    invert_colors: false,
                    slots: vec![WidgetSlotConfig::default(), WidgetSlotConfig::default()],
                });
                self.selected_screen_idx = cfg.screens.len() - 1;
                *dirty = true;
            }
            if ui
                .button(Localizer::get("Ui_AddPeripheralsScreen"))
                .clicked()
            {
                cfg.screens.push(ConfigPresets::create_peripherals_screen());
                self.selected_screen_idx = cfg.screens.len() - 1;
                *dirty = true;
            }
            if ui.button(Localizer::get("Ui_PresetDefault")).clicked() {
                cfg.screens = ConfigPresets::create_default().screens;
                self.selected_screen_idx = 0;
                *dirty = true;
            }
            if ui.button(Localizer::get("Ui_PresetGrid")).clicked() {
                cfg.screens = ConfigPresets::create_telemetry_grid_preset_screens();
                self.selected_screen_idx = 0;
                *dirty = true;
            }
            if ui.button(Localizer::get("Ui_ExportJson")).clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("JSON", &["json"])
                    .set_file_name("rusty-engine-config.json")
                    .save_file()
                && self.config_service.export_to(cfg, &path).is_ok()
            {
                self.status_toast = Some(Localizer::get("Toast_ConfigExported"));
            }
            if ui.button(Localizer::get("Ui_ImportJson")).clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("JSON", &["json"])
                    .pick_file()
                && let Ok(imported) = self.config_service.import_from(&path)
            {
                Localizer::set_language_opt(imported.language.as_deref());
                *cfg = imported;
                self.selected_screen_idx = 0;
                *dirty = true;
                self.status_toast = Some(Localizer::get("Toast_ConfigImported"));
            }
        });

        ui.separator();
        ui.columns(2, |cols| {
            cols[0].heading(Localizer::get("Ui_Screens"));
            let mut remove_idx = None;
            let mut dup_idx = None;
            for (idx, sc) in cfg.screens.iter_mut().enumerate() {
                cols[0].horizontal(|ui| {
                    if ui.checkbox(&mut sc.enabled, "").changed() {
                        *dirty = true;
                    }
                    if ui
                        .selectable_label(self.selected_screen_idx == idx, &sc.name)
                        .clicked()
                    {
                        self.selected_screen_idx = idx;
                        self.send_command(IpcCommand::SelectScreen(sc.id.clone()));
                    }
                    if ui.small_button(Localizer::get("Ui_Duplicate")).clicked() {
                        dup_idx = Some(idx);
                    }
                    if ui.small_button("X").clicked() {
                        remove_idx = Some(idx);
                    }
                });
            }
            if let Some(i) = dup_idx {
                let cloned = cfg.screens[i].duplicate();
                cfg.screens.insert(i + 1, cloned);
                *dirty = true;
            }
            if let Some(i) = remove_idx
                && cfg.screens.len() > 1
            {
                cfg.screens.remove(i);
                self.selected_screen_idx = self.selected_screen_idx.min(cfg.screens.len() - 1);
                *dirty = true;
            }

            if let Some(screen) = cfg.screens.get_mut(self.selected_screen_idx) {
                cols[1].heading(Localizer::get("Ui_ScreenEditor"));
                cols[1].horizontal(|ui| {
                    ui.label(Localizer::get("Ui_Name"));
                    if ui.text_edit_singleline(&mut screen.name).changed() {
                        screen.name_key = None;
                        *dirty = true;
                    }
                });
                cols[1].horizontal(|ui| {
                    ui.label(Localizer::get("Ui_DurationSeconds"));
                    if ui
                        .add(egui::Slider::new(&mut screen.duration_seconds, 1..=60))
                        .changed()
                    {
                        *dirty = true;
                    }
                });
                egui::ComboBox::from_label(Localizer::get("Ui_Layout"))
                    .selected_text(MetricCatalog::layout_display_name(screen.layout))
                    .show_ui(&mut cols[1], |ui| {
                        for layout in [
                            LayoutTemplate::TwoLines,
                            LayoutTemplate::ThreeLines,
                            LayoutTemplate::Grid2x2,
                            LayoutTemplate::ProgressBars,
                            LayoutTemplate::Sparkline,
                            LayoutTemplate::HeroSingle,
                        ] {
                            if ui
                                .selectable_value(
                                    &mut screen.layout,
                                    layout,
                                    MetricCatalog::layout_display_name(layout),
                                )
                                .changed()
                            {
                                *dirty = true;
                            }
                        }
                    });
                cols[1].horizontal(|ui| {
                    if ui
                        .checkbox(&mut screen.show_icons, Localizer::get("Ui_Icons"))
                        .changed()
                    {
                        *dirty = true;
                    }
                    if ui
                        .checkbox(&mut screen.show_dividers, Localizer::get("Ui_Dividers"))
                        .changed()
                    {
                        *dirty = true;
                    }
                    if ui
                        .checkbox(&mut screen.invert_colors, Localizer::get("Ui_Invert"))
                        .changed()
                    {
                        *dirty = true;
                    }
                });

                let req = MetricCatalog::required_slot_count(screen.layout);
                while screen.slots.len() < req {
                    screen.slots.push(WidgetSlotConfig {
                        primary_metric: MetricType::None,
                        ..Default::default()
                    });
                }

                for (s_idx, slot) in screen.slots.iter_mut().take(req).enumerate() {
                    cols[1].separator();
                    let slot_idx_str = (s_idx + 1).to_string();
                    cols[1].label(
                        RichText::new(Localizer::format("Screen_SlotHeader", &[&slot_idx_str]))
                            .strong(),
                    );
                    egui::ComboBox::from_id_salt(("prim", s_idx))
                        .selected_text(MetricCatalog::get(slot.primary_metric).display_name())
                        .show_ui(&mut cols[1], |ui| {
                            for m in MetricCatalog::ALL {
                                if ui
                                    .selectable_value(
                                        &mut slot.primary_metric,
                                        m.metric_type,
                                        m.display_name(),
                                    )
                                    .changed()
                                {
                                    *dirty = true;
                                }
                            }
                        });
                    egui::ComboBox::from_id_salt(("sec", s_idx))
                        .selected_text(MetricCatalog::get(slot.secondary_metric).display_name())
                        .show_ui(&mut cols[1], |ui| {
                            for m in MetricCatalog::ALL {
                                if ui
                                    .selectable_value(
                                        &mut slot.secondary_metric,
                                        m.metric_type,
                                        m.display_name(),
                                    )
                                    .changed()
                                {
                                    *dirty = true;
                                }
                            }
                        });
                    cols[1].horizontal(|ui| {
                        if ui
                            .checkbox(
                                &mut slot.show_progress_bar,
                                Localizer::get("Ui_ProgressBar"),
                            )
                            .changed()
                        {
                            *dirty = true;
                        }
                        if screen.layout == LayoutTemplate::Sparkline {
                            egui::ComboBox::from_id_salt(("spark", s_idx))
                                .selected_text(Localizer::get(&format!(
                                    "SparklineStyle_{:?}",
                                    slot.sparkline_style
                                )))
                                .show_ui(ui, |ui| {
                                    for st in [
                                        SparklineStyle::FilledArea,
                                        SparklineStyle::Line,
                                        SparklineStyle::Bars,
                                    ] {
                                        if ui
                                            .selectable_value(
                                                &mut slot.sparkline_style,
                                                st,
                                                Localizer::get(&format!("SparklineStyle_{st:?}")),
                                            )
                                            .changed()
                                        {
                                            *dirty = true;
                                        }
                                    }
                                });
                        }
                    });
                }
            }
        });
    }

    fn render_pill_tab(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        cfg: &mut AppConfig,
        peripherals: &[PeripheralState],
        dirty: &mut bool,
        reset_pill_pos: &mut bool,
    ) {
        ui.heading(Localizer::get("Pill_Title"));
        ui.add_space(6.0);

        // Live preview of the Floating Pill Widget directly inside the editor!
        let preview = self.pill_renderer.render(
            peripherals,
            &cfg.pill_widget,
            &cfg.peripherals,
            &cfg.battery_alert,
            1.0,
        );
        let img = ColorImage::from_rgba_unmultiplied(
            [preview.width as usize, preview.height as usize],
            &preview.rgba,
        );
        let tex = self.pill_texture.get_or_insert_with(|| {
            ctx.load_texture("pill_preview", img.clone(), TextureOptions::LINEAR)
        });
        tex.set(img, TextureOptions::LINEAR);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.label(Localizer::get("Ui_LivePreview"));
            ui.image((
                tex.id(),
                egui::vec2(preview.width as f32, preview.height as f32),
            ));
        });

        ui.add_space(8.0);
        let p = &mut cfg.pill_widget;
        *dirty |= ui
            .checkbox(&mut p.enabled, Localizer::get("Pill_Enable"))
            .changed();
        *dirty |= ui
            .checkbox(&mut p.always_on_top, Localizer::get("Pill_AlwaysOnTop"))
            .changed();
        *dirty |= ui
            .checkbox(&mut p.lock_position, Localizer::get("Pill_LockPosition"))
            .changed();
        *dirty |= ui
            .checkbox(&mut p.click_through, Localizer::get("Pill_ClickThrough"))
            .changed();
        *dirty |= ui
            .checkbox(&mut p.show_dpi, Localizer::get("Pill_ShowDpi"))
            .changed();
        *dirty |= ui
            .checkbox(
                &mut p.show_polling_rate,
                Localizer::get("Pill_ShowPollingRate"),
            )
            .changed();
        *dirty |= ui
            .checkbox(&mut p.hide_offline, Localizer::get("Pill_HideOffline"))
            .changed();
        *dirty |= ui
            .checkbox(&mut p.dim_asleep, Localizer::get("Pill_DimAsleep"))
            .changed();
        *dirty |= ui
            .checkbox(
                &mut p.flash_on_dpi_change,
                Localizer::get("Pill_FlashOnDpi"),
            )
            .changed();

        ui.add_space(6.0);
        *dirty |= ui
            .add(egui::Slider::new(&mut p.opacity, 0.35..=1.0).text(Localizer::get("Pill_Opacity")))
            .changed();
        *dirty |= ui
            .add(egui::Slider::new(&mut p.scale, 0.75..=2.0).text(Localizer::get("Pill_Scale")))
            .changed();

        ui.horizontal(|ui| {
            ui.label(Localizer::get("Pill_Orientation"));
            *dirty |= ui
                .selectable_value(
                    &mut p.orientation,
                    PillOrientation::Horizontal,
                    Localizer::get("Pill_Horizontal"),
                )
                .changed();
            *dirty |= ui
                .selectable_value(
                    &mut p.orientation,
                    PillOrientation::Vertical,
                    Localizer::get("Pill_Vertical"),
                )
                .changed();
        });

        ui.horizontal(|ui| {
            ui.label(Localizer::get("Ui_Theme"));
            *dirty |= ui
                .selectable_value(
                    &mut p.theme,
                    PillTheme::DarkSteel,
                    Localizer::get("Ui_ThemeDarkSteel"),
                )
                .changed();
            *dirty |= ui
                .selectable_value(
                    &mut p.theme,
                    PillTheme::Light,
                    Localizer::get("Ui_ThemeLight"),
                )
                .changed();
            *dirty |= ui
                .selectable_value(
                    &mut p.theme,
                    PillTheme::AutoWindows,
                    Localizer::get("Ui_ThemeAuto"),
                )
                .changed();
        });

        if ui.button(Localizer::get("Pill_ResetPosition")).clicked() {
            p.pos_x = None;
            p.pos_y = None;
            *reset_pill_pos = true;
            *dirty = true;
        }
    }

    fn render_peripherals_tab(
        &mut self,
        ui: &mut egui::Ui,
        cfg: &mut AppConfig,
        peripherals: &[PeripheralState],
        dirty: &mut bool,
    ) {
        ui.heading(Localizer::get("Peripherals_Title"));
        ui.horizontal(|ui| {
            *dirty |= ui
                .checkbox(
                    &mut cfg.peripherals.enable_hid_24ghz,
                    Localizer::get("Ui_Hid24"),
                )
                .changed();
            *dirty |= ui
                .checkbox(
                    &mut cfg.peripherals.enable_bluetooth,
                    Localizer::get("Ui_Bluetooth"),
                )
                .changed();
            *dirty |= ui
                .checkbox(
                    &mut cfg.peripherals.enable_controllers,
                    Localizer::get("Ui_Controllers"),
                )
                .changed();
        });
        *dirty |= ui
            .checkbox(
                &mut cfg.peripherals.incott_li_ion_curve,
                Localizer::get("Peripherals_IncottCurve"),
            )
            .changed();
        *dirty |= ui
            .checkbox(
                &mut cfg.peripherals.keep_cached_when_headset_off,
                Localizer::get("Ui_KeepCachedHeadset"),
            )
            .changed();

        if ui
            .button(Localizer::get("Peripherals_CopyReport"))
            .clicked()
        {
            self.send_command(IpcCommand::GetDiagnosticReport);
        }

        ui.separator();
        if peripherals.is_empty() {
            ui.label(Localizer::get("Peripherals_NoneDetected"));
        } else {
            for dev in peripherals {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&dev.default_name).strong());
                        let kind_label = match dev.kind {
                            PeripheralKind::Mouse => Localizer::get("Peripherals_KindMouse"),
                            PeripheralKind::Headset => Localizer::get("Peripherals_KindHeadset"),
                            PeripheralKind::Earbuds => Localizer::get("Peripherals_KindEarbuds"),
                            PeripheralKind::Keyboard => Localizer::get("Peripherals_KindKeyboard"),
                            PeripheralKind::Controller => {
                                Localizer::get("Peripherals_KindController")
                            }
                            PeripheralKind::Other => Localizer::get("Peripherals_KindOther"),
                        };
                        ui.label(format!(
                            "({kind_label} · {})",
                            dev.connection.display_label()
                        ));
                        let status_text = match dev.status {
                            DeviceStatus::Online => Localizer::get("Peripherals_StatusOnline"),
                            DeviceStatus::Charging => Localizer::get("Peripherals_StatusCharging"),
                            DeviceStatus::Full => Localizer::get("Peripherals_StatusFull"),
                            DeviceStatus::Asleep => Localizer::get("Peripherals_StatusAsleep"),
                            DeviceStatus::Offline => Localizer::get("Peripherals_StatusOffline"),
                        };
                        ui.label(format!("[{status_text}]"));

                        if let Some(pct) = dev.effective_battery_percent() {
                            ui.label(RichText::new(format!("{pct}%")).strong());
                        }
                        if let Some(dpi) = &dev.dpi {
                            ui.label(format!("{} DPI", dpi.dpi_x));
                        }
                    });

                    ui.horizontal(|ui| {
                        let mut hidden = cfg.peripherals.hidden_devices.contains(&dev.id);
                        if ui
                            .checkbox(&mut hidden, Localizer::get("Ui_HideOnPill"))
                            .changed()
                        {
                            if hidden {
                                cfg.peripherals.hidden_devices.push(dev.id.clone());
                            } else {
                                cfg.peripherals.hidden_devices.retain(|h| h != &dev.id);
                            }
                            *dirty = true;
                        }
                        let mut alias_buf = cfg
                            .peripherals
                            .device_aliases
                            .get(&dev.id)
                            .cloned()
                            .unwrap_or_default();
                        ui.label(Localizer::get("Ui_Alias"));
                        if ui
                            .add(egui::TextEdit::singleline(&mut alias_buf).desired_width(100.0))
                            .changed()
                        {
                            if alias_buf.trim().is_empty() {
                                cfg.peripherals.device_aliases.remove(&dev.id);
                            } else {
                                cfg.peripherals
                                    .device_aliases
                                    .insert(dev.id.clone(), alias_buf);
                            }
                            *dirty = true;
                        }
                    });
                });
            }
        }
    }

    fn render_alerts_tab(
        &mut self,
        ui: &mut egui::Ui,
        cfg: &mut AppConfig,
        cpu_temp_c: Option<f32>,
        gpu_temp_c: Option<f32>,
        dirty: &mut bool,
    ) {
        ui.heading(Localizer::get("Alerts_Title"));
        *dirty |= ui
            .checkbox(
                &mut cfg.temperature_alert.enabled,
                Localizer::get("Alerts_Enable"),
            )
            .changed();
        *dirty |= ui
            .add(
                egui::Slider::new(
                    &mut cfg.temperature_alert.cpu_temp_threshold_c,
                    40.0..=115.0,
                )
                .text(Localizer::get("Alerts_CpuThreshold")),
            )
            .changed();
        *dirty |= ui
            .add(
                egui::Slider::new(
                    &mut cfg.temperature_alert.gpu_temp_threshold_c,
                    40.0..=115.0,
                )
                .text(Localizer::get("Alerts_GpuThreshold")),
            )
            .changed();
        *dirty |= ui
            .checkbox(
                &mut cfg.temperature_alert.flash_invert,
                Localizer::get("Alerts_Flash"),
            )
            .changed();
        *dirty |= ui
            .checkbox(
                &mut cfg.temperature_alert.override_active_screen,
                Localizer::get("Alerts_Override"),
            )
            .changed();

        let cpu_str = cpu_temp_c
            .map(|t| format!("{t:.1}°C"))
            .unwrap_or_else(|| "--".to_string());
        let gpu_str = gpu_temp_c
            .map(|t| format!("{t:.1}°C"))
            .unwrap_or_else(|| "--".to_string());
        ui.label(format!("CPU: {cpu_str} | GPU: {gpu_str}"));

        if ui.button(Localizer::get("Alerts_Test")).clicked() {
            self.send_command(IpcCommand::TriggerTestAlert);
        }

        ui.separator();
        ui.heading(Localizer::get("Alerts_BatterySection"));
        *dirty |= ui
            .checkbox(
                &mut cfg.battery_alert.enabled,
                Localizer::get("Alerts_BatteryEnable"),
            )
            .changed();
        *dirty |= ui
            .add(
                egui::Slider::new(&mut cfg.battery_alert.default_threshold_percent, 5..=40)
                    .text(Localizer::get("Alerts_BatteryThreshold")),
            )
            .changed();
    }

    fn render_sensors_tab(
        &mut self,
        ui: &mut egui::Ui,
        all_sensors: &[rusty_engine_core::models::SensorInfo],
    ) {
        ui.horizontal(|ui| {
            ui.label(Localizer::get("Ui_Filter"));
            ui.text_edit_singleline(&mut self.sensor_filter);
        });
        ui.separator();
        let needle = self.sensor_filter.to_ascii_lowercase();
        egui::Grid::new("sensors_grid")
            .striped(true)
            .num_columns(5)
            .show(ui, |ui| {
                ui.strong(Localizer::get("Ui_Component"));
                ui.strong(Localizer::get("Ui_Sensor"));
                ui.strong(Localizer::get("Ui_Type"));
                ui.strong(Localizer::get("Ui_Value"));
                ui.strong(Localizer::get("Ui_Identifier"));
                ui.end_row();
                for s in all_sensors {
                    if !needle.is_empty()
                        && !s.hardware_name.to_ascii_lowercase().contains(&needle)
                        && !s.sensor_name.to_ascii_lowercase().contains(&needle)
                        && !s.identifier.to_ascii_lowercase().contains(&needle)
                    {
                        continue;
                    }
                    ui.label(&s.hardware_name);
                    ui.label(&s.sensor_name);
                    ui.label(&s.sensor_type);
                    let val_str = s
                        .value
                        .map(|v| format!("{v:.1} {}", s.unit))
                        .unwrap_or_else(|| "--".to_string());
                    ui.label(val_str);
                    if ui.small_button(&s.identifier).clicked() {
                        ui.ctx().copy_text(s.identifier.clone());
                        self.status_toast =
                            Some(Localizer::format("Toast_Copied", &[&s.identifier]));
                    }
                    ui.end_row();
                }
            });
    }

    fn render_settings_tab(
        &mut self,
        ui: &mut egui::Ui,
        cfg: &mut AppConfig,
        gpu_devices: &[String],
        dirty: &mut bool,
    ) {
        let active_lang = AppLanguage::resolve(cfg.language.as_deref());
        egui::ComboBox::from_label("Language / Język / Мова")
            .selected_text(active_lang.native_name())
            .show_ui(ui, |ui| {
                for lang in AppLanguage::ALL {
                    if ui
                        .selectable_label(active_lang == lang, lang.native_name())
                        .clicked()
                    {
                        cfg.language = Some(lang.code().to_string());
                        Localizer::set_language(lang);
                        localize_screen_names(cfg);
                        *dirty = true;
                    }
                }
            });

        egui::ComboBox::from_label(Localizer::get("Ui_OledProfile"))
            .selected_text(OledDeviceSpec::from_profile(cfg.device_profile).display_name)
            .show_ui(ui, |ui| {
                for spec in OledDeviceSpec::ALL {
                    if ui
                        .selectable_value(&mut cfg.device_profile, spec.profile, spec.display_name)
                        .changed()
                    {
                        *dirty = true;
                    }
                }
            });

        ui.horizontal(|ui| {
            ui.label(Localizer::get("Ui_RenderMode"));
            *dirty |= ui
                .selectable_value(
                    &mut cfg.render_mode,
                    OledRenderMode::Bitmap,
                    Localizer::get("Ui_BitmapMode"),
                )
                .changed();
            *dirty |= ui
                .selectable_value(
                    &mut cfg.render_mode,
                    OledRenderMode::TextFallback,
                    Localizer::get("Ui_TextFallback"),
                )
                .changed();
        });

        *dirty |= ui
            .add(
                egui::Slider::new(&mut cfg.refresh_interval_ms, 250..=5000)
                    .text(Localizer::get("Ui_RefreshMs")),
            )
            .changed();
        *dirty |= ui
            .checkbox(
                &mut cfg.enable_pixel_shift,
                Localizer::get("Settings_PixelShift"),
            )
            .changed();
        *dirty |= ui
            .add(
                egui::Slider::new(&mut cfg.pixel_shift_interval_minutes, 1..=60)
                    .text(Localizer::get("Ui_PixelShift")),
            )
            .changed();

        ui.horizontal(|ui| {
            ui.label(Localizer::get("Ui_TempUnit"));
            *dirty |= ui
                .selectable_value(&mut cfg.temperature_unit, TemperatureUnit::Celsius, "°C")
                .changed();
            *dirty |= ui
                .selectable_value(&mut cfg.temperature_unit, TemperatureUnit::Fahrenheit, "°F")
                .changed();
        });

        ui.horizontal(|ui| {
            ui.label(Localizer::get("Ui_NetUnit"));
            *dirty |= ui
                .selectable_value(
                    &mut cfg.network_speed_unit,
                    NetworkSpeedUnit::BytesPerSecond,
                    "KB/s & MB/s",
                )
                .changed();
            *dirty |= ui
                .selectable_value(
                    &mut cfg.network_speed_unit,
                    NetworkSpeedUnit::BitsPerSecond,
                    "Kbps & Mbps",
                )
                .changed();
        });

        if !gpu_devices.is_empty() {
            egui::ComboBox::from_label("GPU")
                .selected_text(
                    cfg.selected_gpu_name
                        .clone()
                        .unwrap_or_else(|| Localizer::get("Ui_GpuAutoDiscrete")),
                )
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(
                            cfg.selected_gpu_name.is_none(),
                            Localizer::get("Ui_Auto"),
                        )
                        .clicked()
                    {
                        cfg.selected_gpu_name = None;
                        *dirty = true;
                    }
                    for g in gpu_devices {
                        if ui
                            .selectable_label(cfg.selected_gpu_name.as_deref() == Some(g), g)
                            .clicked()
                        {
                            cfg.selected_gpu_name = Some(g.clone());
                            *dirty = true;
                        }
                    }
                });
        }

        ui.separator();
        if ui
            .checkbox(
                &mut cfg.start_with_windows,
                Localizer::get("Ui_StartStandard"),
            )
            .changed()
        {
            if cfg.start_with_windows && cfg.start_with_windows_elevated {
                match windows_sys::set_elevated_startup_enabled(false) {
                    Ok(()) => {
                        cfg.start_with_windows_elevated = false;
                        windows_sys::set_startup_enabled(true);
                    }
                    Err(err) => {
                        cfg.start_with_windows = false;
                        self.status_toast = Some(err);
                    }
                }
            } else {
                windows_sys::set_startup_enabled(cfg.start_with_windows);
            }
            *dirty = true;
        }
        if ui
            .checkbox(
                &mut cfg.start_with_windows_elevated,
                Localizer::get("Settings_StartElevated"),
            )
            .changed()
        {
            match windows_sys::set_elevated_startup_enabled(cfg.start_with_windows_elevated) {
                Ok(()) => {
                    if cfg.start_with_windows_elevated {
                        cfg.start_with_windows = false;
                    }
                    self.status_toast = Some(if cfg.start_with_windows_elevated {
                        Localizer::get("Toast_ElevatedOn")
                    } else {
                        Localizer::get("Toast_ElevatedOff")
                    });
                }
                Err(err) => {
                    cfg.start_with_windows_elevated = windows_sys::is_elevated_startup_enabled();
                    self.status_toast = Some(err);
                }
            }
            *dirty = true;
        }
        *dirty |= ui
            .checkbox(
                &mut cfg.start_minimized_to_tray,
                Localizer::get("Ui_StartMinimized"),
            )
            .changed();
        *dirty |= ui
            .checkbox(
                &mut cfg.minimize_to_tray_on_close,
                Localizer::get("Ui_MinimizeOnClose"),
            )
            .changed();

        ui.separator();
        ui.heading(Localizer::get("Updater_SectionTitle"));
        let mode_label = match self.snapshot.install_mode {
            InstallMode::InstalledPerMachine => Localizer::get("Updater_ModePerMachine"),
            InstallMode::InstalledPerUser => Localizer::get("Updater_ModePerUser"),
            InstallMode::Portable => Localizer::get("Updater_ModePortable"),
        };
        ui.label(Localizer::format(
            "Updater_CurrentVersion",
            &[&self.snapshot.app_version, &mode_label],
        ));
        ui.label(if self.snapshot.release_signing_enforced {
            Localizer::get("Updater_VerifySigned")
        } else {
            Localizer::get("Updater_VerifySha256")
        });
        let last_checked_str = cfg
            .updater
            .last_checked_utc
            .as_deref()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| {
                dt.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_else(|| Localizer::get("Updater_NeverChecked"));
        ui.label(Localizer::format(
            "Updater_LastChecked",
            &[&last_checked_str],
        ));

        *dirty |= ui
            .checkbox(
                &mut cfg.updater.auto_check_enabled,
                Localizer::get("Updater_AutoCheck"),
            )
            .changed();
        if ui
            .checkbox(
                &mut cfg.updater.include_prereleases,
                Localizer::get("Updater_IncludePrereleases"),
            )
            .changed()
        {
            cfg.updater.last_etag = None;
            *dirty = true;
        }

        let upd_busy = self.snapshot.update_status.is_busy();
        let upd_status = self.snapshot.update_status.clone();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !upd_busy,
                    egui::Button::new(Localizer::get("Updater_CheckNow")),
                )
                .clicked()
            {
                self.send_command(IpcCommand::CheckForUpdates);
            }
            match &upd_status {
                UpdateStatus::Checking => {
                    ui.label(Localizer::get("Updater_Checking"));
                }
                UpdateStatus::UpToDate => {
                    ui.colored_label(
                        Color32::from_rgb(76, 217, 130),
                        Localizer::get("Updater_UpToDate"),
                    );
                }
                UpdateStatus::Available(rel) => {
                    ui.colored_label(
                        Color32::from_rgb(100, 210, 255),
                        Localizer::format("Updater_AvailableBanner", &[&rel.version]),
                    );
                    if ui.button(Localizer::get("Updater_UpdateNow")).clicked() {
                        self.send_command(IpcCommand::DownloadAndInstallUpdate);
                    }
                }
                UpdateStatus::Error(err) => {
                    ui.colored_label(
                        Color32::from_rgb(245, 86, 86),
                        Localizer::format("Updater_Error", &[err]),
                    );
                }
                _ => {}
            }
        });
    }
}

fn apply_steelseries_dark_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = Color32::from_rgb(18, 21, 28);
    visuals.panel_fill = Color32::from_rgb(18, 21, 28);
    visuals.selection.bg_fill = Color32::from_rgb(255, 90, 31);
    visuals.widgets.active.bg_fill = Color32::from_rgb(255, 90, 31);
    ctx.set_visuals(visuals);
}
