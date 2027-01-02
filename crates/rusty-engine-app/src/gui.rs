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
    OledRenderMode, PillOrientation, PillTheme, ScreenConfig, SensorInfo, SparklineStyle,
    TemperatureUnit, WidgetSlotConfig, localize_screen_names,
};
use rusty_engine_core::peripherals::{DeviceStatus, PeripheralKind, PeripheralState};
use rusty_engine_core::updater::{InstallMode, UPDATES_ENABLED, UpdateStatus};

use crate::ipc::{EditorSnapshot, IpcClient, IpcCommand, IpcResponse};
use crate::pill_renderer::PillRenderer;
use crate::theme::{self, Palette};
use crate::undo::UndoHistory;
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
            theme::install(&cc.egui_ctx);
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

struct PresetName {
    text: String,
    renames_active: bool,
}

struct Toast {
    text: String,
    is_error: bool,
    until: Instant,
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
    status_toast: Option<Toast>,
    undo: UndoHistory,
    /// Identifies the current mouse press, so that one drag is one undo step.
    press_id: Option<u64>,
    /// The user is working on the selected screen, so the keyboard keeps showing it.
    editing_screen: bool,
    pinned_screen: Option<String>,
    title_bar_theme: Option<PillTheme>,
    /// Name being typed for a preset.
    preset_name: Option<PresetName>,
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
            undo: UndoHistory::default(),
            press_id: None,
            editing_screen: false,
            pinned_screen: None,
            title_bar_theme: None,
            preset_name: None,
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

    fn notify(&mut self, text: String) {
        self.status_toast = Some(Toast {
            text,
            is_error: false,
            until: Instant::now() + Duration::from_secs(8),
        });
    }

    fn notify_error(&mut self, text: String) {
        self.status_toast = Some(Toast {
            text,
            is_error: true,
            until: Instant::now() + Duration::from_secs(15),
        });
    }

    fn undo_last_change(&mut self) {
        let Some(cfg) = self.undo.undo(&self.cfg) else {
            return;
        };
        self.cfg = cfg;
        Localizer::set_language_opt(self.cfg.language.as_deref());
        self.selected_screen_idx = self
            .selected_screen_idx
            .min(self.cfg.screens.len().saturating_sub(1));
        self.status_toast = None;
        self.save_config(false);
    }

    /// Changes made in the same gesture share one undo step: a mouse press, or the keyboard
    /// focus while typing. The press is remembered for the frame that releases it.
    fn current_gesture(&mut self, ctx: &egui::Context) -> Option<u64> {
        let (pressed_at, released) =
            ctx.input(|i| (i.pointer.press_start_time(), i.pointer.any_released()));
        if let Some(time) = pressed_at {
            self.press_id = Some(time.to_bits());
        } else if !released {
            self.press_id = None;
        }
        self.press_id
            .or_else(|| ctx.memory(|m| m.focused()).map(|id| id.value()))
    }

    /// Keeps the edited screen on the keyboard while this window is in use.
    fn sync_pinned_screen(&mut self, ctx: &egui::Context) {
        self.editing_screen &= self.tab == ActiveTab::Screens;
        let focused = ctx.input(|i| i.viewport().focused != Some(false));
        let wanted = (self.cfg.pin_edited_screen && self.editing_screen && focused)
            .then(|| self.cfg.screens.get(self.selected_screen_idx))
            .flatten()
            .filter(|s| self.cfg.peripherals.enabled || !s.is_peripherals_only())
            .map(|s| s.id.clone());
        if wanted != self.pinned_screen {
            self.pinned_screen = wanted.clone();
            self.send_command(IpcCommand::PinScreen(wanted));
        }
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
            self.notify(Localizer::get("Toast_DiagCopied"));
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

        let app_theme = self.cfg.app_theme;
        theme::apply(ctx, app_theme);
        if self.title_bar_theme.replace(app_theme) != Some(app_theme) {
            theme::apply_to_title_bar(ctx, app_theme);
        }

        // Check async PawnIO installer worker completion without blocking UI
        if let Some(rx) = &self.pawnio_rx
            && let Ok(res) = rx.try_recv()
        {
            self.pawnio_rx = None;
            match res {
                PawnIoSetupResult::Installed => {
                    self.send_command(IpcCommand::ReloadPawnIoDriver);
                    self.snapshot.pawnio_installed = true;
                    self.notify(Localizer::get("Toast_PawnIoInstalled"));
                }
                PawnIoSetupResult::RestartRequired => {
                    self.snapshot.pawnio_installed = true;
                    self.notify(Localizer::get("Toast_PawnIoRestart"));
                }
                PawnIoSetupResult::NotInstalled => {
                    self.notify(Localizer::get("Toast_PawnIoCancelled"));
                }
            }
        }

        let gesture = self.current_gesture(ctx);
        let mut cfg_dirty = false;
        let mut reset_pill_pos = false;
        let mut undo_clicked = false;

        // Top bar: brand, GameSense status, live OLED preview & playback controls
        egui::TopBottomPanel::top("top_header").show(ctx, |ui| {
            let pal = Palette::of(ui.visuals());
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("RustyEngine")
                        .size(20.0)
                        .strong()
                        .color(pal.accent),
                );
                ui.separator();

                let (dot_color, label) = match self.snapshot.gamesense_state.as_str() {
                    "Connected" => (
                        pal.success,
                        Localizer::format(
                            "Connection_Connected",
                            &[&self.snapshot.device_display_name],
                        ),
                    ),
                    "Connecting" => (pal.warning, Localizer::get("Connection_Connecting")),
                    "Error" => (
                        pal.error,
                        Localizer::format(
                            "Connection_Error",
                            &[self
                                .snapshot
                                .gamesense_error
                                .as_deref()
                                .unwrap_or(&Localizer::get("Connection_UnknownError"))],
                        ),
                    ),
                    _ => (pal.muted, Localizer::get("Connection_Disconnected")),
                };
                let (dot_rect, _) =
                    ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter()
                    .circle_filled(dot_rect.center(), 4.5, dot_color);
                ui.colored_label(dot_color, label);

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("⏭").clicked() {
                        self.editing_screen = false;
                        self.pinned_screen = None;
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
                        self.editing_screen = false;
                        self.pinned_screen = None;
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
                        .fill(pal.info_banner)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.colored_label(
                                    pal.info,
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
                        .fill(pal.info_banner)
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
                        .fill(pal.info_banner)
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
                        .fill(pal.success_banner)
                        .show(ui, |ui| {
                            ui.label(Localizer::format("Updater_Launching", &[version]));
                        });
                }
                UpdateStatus::Error(err) => {
                    ui.add_space(4.0);
                    egui::Frame::group(ui.style())
                        .fill(pal.error_banner)
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.colored_label(
                                    pal.error_banner_text,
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
                    .fill(pal.warning_banner)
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
                        .stroke(egui::Stroke::new(1.5_f32, pal.accent))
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
                        let timing = if self.pinned_screen.is_some() {
                            Localizer::get("Status_Pinned")
                        } else {
                            format!("{:.0}{sec_unit}", self.snapshot.seconds_remaining)
                        };
                        ui.label(format!("{} | {timing}", self.snapshot.device_display_name));
                        if let Some(error) = &self.snapshot.config_save_error {
                            ui.colored_label(pal.error, Localizer::format("Save_Error", &[error]));
                        }
                        if self
                            .status_toast
                            .as_ref()
                            .is_some_and(|t| Instant::now() >= t.until)
                        {
                            self.status_toast = None;
                        }
                        if let Some(toast) = &self.status_toast {
                            let color = if toast.is_error {
                                pal.error
                            } else {
                                pal.success
                            };
                            ui.colored_label(color, &toast.text);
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
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    undo_clicked = ui
                        .add_enabled(
                            !self.undo.is_empty(),
                            egui::Button::new(format!("↩ {}", Localizer::get("Ui_Undo"))),
                        )
                        .on_hover_text(Localizer::get("Ui_UndoHint"))
                        .clicked();
                });
            });
            ui.add_space(4.0);
        });

        // Text fields keep their own Ctrl+Z for what was typed.
        let undo_key = !ctx.wants_keyboard_input()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Z));
        if undo_clicked || undo_key {
            self.undo_last_change();
        }

        let mut cfg = self.cfg.clone();
        let peripherals = self.snapshot.peripherals.clone();
        let gpu_devices = self.snapshot.gpu_devices.clone();
        let all_sensors = self.snapshot.all_sensors.clone();
        let cpu_temp_c = self.snapshot.cpu_temp_c;
        let gpu_temp_c = self.snapshot.gpu_temp_c;

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| match self.tab {
                ActiveTab::Screens => {
                    self.render_screens_tab(
                        ui,
                        &mut cfg,
                        &all_sensors,
                        &peripherals,
                        &mut cfg_dirty,
                    );
                    self.editing_screen |= cfg_dirty;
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
            let before = std::mem::replace(&mut self.cfg, cfg);
            self.save_config(reset_pill_pos);
            self.undo.record(&before, &self.cfg, gesture);
        }
        self.sync_pinned_screen(ctx);
    }
}

/// Main switch of a tab: a slider with a label that can be clicked too.
fn switch(ui: &mut egui::Ui, on: &mut bool, label: String) -> egui::Response {
    ui.horizontal(|ui| {
        let height = ui.spacing().interact_size.y;
        let (rect, mut response) =
            ui.allocate_exact_size(egui::vec2(height * 2.0, height), egui::Sense::click());
        let text = ui.add(
            egui::Label::new(RichText::new(label).strong())
                .selectable(false)
                .sense(egui::Sense::click()),
        );
        if response.clicked() || text.clicked() {
            *on = !*on;
            response.mark_changed();
        }
        let position = ui.ctx().animate_bool_responsive(response.id, *on);
        let visuals = ui.style().interact_selectable(&response, *on);
        let radius = rect.height() / 2.0;
        let knob_x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), position);
        ui.painter().rect(
            rect,
            radius,
            visuals.bg_fill,
            visuals.fg_stroke,
            egui::StrokeKind::Inside,
        );
        ui.painter().circle_filled(
            egui::pos2(knob_x, rect.center().y),
            radius * 0.6,
            visuals.fg_stroke.color,
        );
        response
    })
    .inner
}

/// Lets the user choose the sensor or device of metrics that need one.
/// A short explanation: quieter than the other texts, but readable in both themes.
fn note(ui: &mut egui::Ui, text: String) -> egui::Response {
    let color = Palette::of(ui.visuals()).muted;
    ui.colored_label(color, text)
}

fn pick_theme(ui: &mut egui::Ui, label: &str, theme: &mut PillTheme) -> bool {
    ui.horizontal(|ui| {
        ui.label(Localizer::get(label));
        let mut changed = false;
        for (value, name) in [
            (PillTheme::DarkSteel, "Ui_ThemeDarkSteel"),
            (PillTheme::Light, "Ui_ThemeLight"),
            (PillTheme::AutoWindows, "Ui_ThemeAuto"),
        ] {
            changed |= ui
                .selectable_value(theme, value, Localizer::get(name))
                .changed();
        }
        changed
    })
    .inner
}

fn pick_slot_source(
    ui: &mut egui::Ui,
    slot_idx: usize,
    slot: &mut WidgetSlotConfig,
    all_sensors: &[SensorInfo],
    peripherals: &[PeripheralState],
) -> bool {
    let needs = |m: MetricType| slot.primary_metric == m || slot.secondary_metric == m;
    let (title, options): (String, Vec<(&str, String)>) = if needs(MetricType::CustomSensor) {
        let name = |s: &SensorInfo| {
            format!(
                "{} · {} ({})",
                s.hardware_name, s.sensor_name, s.sensor_type
            )
        };
        (
            Localizer::get("Slot_PickSensor"),
            all_sensors
                .iter()
                .map(|s| (s.identifier.as_str(), name(s)))
                .collect(),
        )
    } else if needs(MetricType::PeripheralBattery) {
        (
            Localizer::get("Slot_PickDevice"),
            peripherals
                .iter()
                .map(|p| (p.id.as_str(), p.default_name.clone()))
                .collect(),
        )
    } else {
        return false;
    };

    let current = slot.custom_sensor_id.clone().unwrap_or_default();
    let selected = options
        .iter()
        .find(|(id, _)| id.eq_ignore_ascii_case(&current))
        .map(|(_, name)| name.clone())
        .unwrap_or_else(|| {
            if current.is_empty() {
                "--".to_string()
            } else {
                current.clone()
            }
        });
    let mut changed = false;
    ui.label(title);
    egui::ComboBox::from_id_salt(("source", slot_idx))
        .width(ui.available_width().min(380.0))
        .truncate()
        .selected_text(selected)
        .show_ui(ui, |ui| {
            for (id, name) in &options {
                if ui.selectable_label(*id == current, name).clicked() {
                    slot.custom_sensor_id = Some((*id).to_string());
                    changed = true;
                }
            }
        });
    changed
}

/// Combo box for an optional device name, where `None` means automatic.
fn pick_optional(
    ui: &mut egui::Ui,
    label: String,
    auto_text: String,
    options: &[String],
    value: &mut Option<String>,
) -> bool {
    let mut changed = false;
    egui::ComboBox::from_label(label)
        .selected_text(value.clone().unwrap_or_else(|| auto_text.clone()))
        .show_ui(ui, |ui| {
            changed |= ui.selectable_value(value, None, auto_text).changed();
            for option in options {
                changed |= ui
                    .selectable_value(value, Some(option.clone()), option)
                    .changed();
            }
        });
    changed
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
    /// Choosing, saving, renaming and deleting presets. Undo covers all of it.
    fn render_preset_row(&mut self, ui: &mut egui::Ui, cfg: &mut AppConfig, dirty: &mut bool) {
        ui.horizontal(|ui| {
            ui.label(Localizer::get("Preset_Label"))
                .on_hover_text(Localizer::get("Preset_Hint"));
            let modified = cfg.is_active_preset_modified();
            let selected = match &cfg.active_preset {
                Some(name) if modified => Localizer::format("Preset_Modified", &[name]),
                Some(name) => name.clone(),
                None => Localizer::get("Preset_None"),
            };
            let mut chosen = None;
            egui::ComboBox::from_id_salt("preset")
                .width(180.0)
                .truncate()
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    if !cfg.presets.is_empty() {
                        note(ui, Localizer::get("Preset_Own"));
                    }
                    for preset in &cfg.presets {
                        let active = cfg.active_preset.as_ref() == Some(&preset.name);
                        if ui.selectable_label(active, &preset.name).clicked() {
                            chosen = Some(preset.name.clone());
                        }
                    }
                    note(ui, Localizer::get("Preset_BuiltIn"));
                    for (key, create) in [
                        (
                            "Ui_PresetDefault",
                            (|| ConfigPresets::create_default().screens) as fn() -> _,
                        ),
                        (
                            "Ui_PresetGrid",
                            ConfigPresets::create_telemetry_grid_preset_screens,
                        ),
                    ] {
                        if ui.selectable_label(false, Localizer::get(key)).clicked() {
                            cfg.screens = create();
                            cfg.active_preset = None;
                            self.selected_screen_idx = 0;
                            self.notify(Localizer::get("Toast_ScreensReplaced"));
                            *dirty = true;
                        }
                    }
                });
            if let Some(name) = chosen
                && cfg.apply_preset(&name)
            {
                self.selected_screen_idx = 0;
                self.notify(Localizer::format("Toast_PresetApplied", &[&name]));
                *dirty = true;
            }

            if let Some(edit) = self.preset_name.take() {
                self.render_preset_name(ui, edit, cfg, dirty);
                return;
            }
            let full = cfg.presets.len() >= AppConfig::MAX_PRESETS;
            if ui
                .add_enabled(!full, egui::Button::new(Localizer::get("Preset_SaveAs")))
                .on_hover_text(Localizer::get("Preset_Hint"))
                .on_disabled_hover_text(Localizer::format(
                    "Preset_Limit",
                    &[&AppConfig::MAX_PRESETS.to_string()],
                ))
                .clicked()
            {
                self.preset_name = Some(PresetName {
                    text: String::new(),
                    renames_active: false,
                });
            }
            let Some(active) = cfg.active_preset.clone() else {
                return;
            };
            if ui
                .add_enabled(modified, egui::Button::new(Localizer::get("Preset_Update")))
                .on_hover_text(Localizer::get("Preset_UpdateHint"))
                .clicked()
                && cfg.save_preset(&active)
            {
                self.notify(Localizer::format("Toast_PresetSaved", &[&active]));
                *dirty = true;
            }
            if ui.button(Localizer::get("Preset_Rename")).clicked() {
                self.preset_name = Some(PresetName {
                    text: active.clone(),
                    renames_active: true,
                });
            }
            if ui.button(Localizer::get("Preset_Delete")).clicked() {
                cfg.delete_active_preset();
                self.notify(Localizer::format("Toast_PresetDeleted", &[&active]));
                *dirty = true;
            }
        });
    }

    fn render_preset_name(
        &mut self,
        ui: &mut egui::Ui,
        mut edit: PresetName,
        cfg: &mut AppConfig,
        dirty: &mut bool,
    ) {
        let field = ui.add(
            egui::TextEdit::singleline(&mut edit.text)
                .id_salt("preset_name")
                .hint_text(Localizer::get("Preset_NameHint"))
                .char_limit(40)
                .desired_width(180.0),
        );
        let confirmed = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let cancelled = ui.input(|i| i.key_pressed(egui::Key::Escape));
        if !field.has_focus() && !field.lost_focus() && edit.text.is_empty() {
            field.request_focus();
        }

        let name = edit.text.trim().to_string();
        let taken = cfg.preset(&name).is_some_and(|p| {
            !edit.renames_active || cfg.active_preset.as_deref() != Some(p.name.as_str())
        });
        let valid = !name.is_empty() && !taken;
        let save = ui
            .add_enabled(valid, egui::Button::new(Localizer::get("Preset_Save")))
            .clicked();
        let cancel = ui.button(Localizer::get("Preset_Cancel")).clicked();
        if taken {
            note(ui, Localizer::get("Preset_NameTaken"));
        }
        if cancel || cancelled {
            return;
        }
        if valid && (save || confirmed) {
            let done = if edit.renames_active {
                cfg.rename_active_preset(&name)
            } else {
                cfg.save_preset(&name)
            };
            if done {
                self.notify(Localizer::format("Toast_PresetSaved", &[&name]));
                *dirty = true;
            }
            return;
        }
        self.preset_name = Some(edit);
    }

    fn render_screens_tab(
        &mut self,
        ui: &mut egui::Ui,
        cfg: &mut AppConfig,
        all_sensors: &[SensorInfo],
        peripherals: &[PeripheralState],
        dirty: &mut bool,
    ) {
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
                .add_enabled(
                    cfg.peripherals.enabled,
                    egui::Button::new(Localizer::get("Ui_AddPeripheralsScreen")),
                )
                .on_disabled_hover_text(Localizer::get("Screens_PeripheralsOff"))
                .clicked()
            {
                cfg.screens.push(ConfigPresets::create_peripherals_screen());
                self.selected_screen_idx = cfg.screens.len() - 1;
                *dirty = true;
            }
            if ui.button(Localizer::get("Ui_ExportJson")).clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("JSON", &["json"])
                    .set_file_name("rusty-engine-config.json")
                    .save_file()
            {
                match self.config_service.export_to(&cfg.without_presets(), &path) {
                    Ok(()) => self.notify(Localizer::get("Toast_ConfigExported")),
                    Err(e) => self
                        .notify_error(Localizer::format("Dialog_ExportFailed", &[&e.to_string()])),
                }
            }
            if ui.button(Localizer::get("Ui_ImportJson")).clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("JSON", &["json"])
                    .pick_file()
            {
                match self.config_service.import_from(&path) {
                    Ok(imported) => {
                        Localizer::set_language_opt(imported.language.as_deref());
                        *cfg = imported.adopt_import(cfg);
                        self.selected_screen_idx = 0;
                        *dirty = true;
                        self.notify(Localizer::get("Toast_ConfigImported"));
                    }
                    Err(e) => {
                        self.notify_error(Localizer::format("Dialog_ImportFailed", &[&e]));
                    }
                }
            }
        });
        self.render_preset_row(ui, cfg, dirty);
        if cfg.render_mode == OledRenderMode::TextFallback {
            ui.horizontal_wrapped(|ui| {
                ui.label(Localizer::get("Preview_TextModeHint"));
                if ui
                    .button(Localizer::get("Preview_EnableGraphics"))
                    .clicked()
                {
                    cfg.render_mode = OledRenderMode::Bitmap;
                    *dirty = true;
                }
            });
        }

        ui.separator();
        let wireless_off = !cfg.peripherals.enabled;
        ui.columns(2, |cols| {
            cols[0].heading(Localizer::get("Ui_Screens"));
            let mut remove_idx = None;
            let mut dup_idx = None;
            for (idx, sc) in cfg.screens.iter_mut().enumerate() {
                cols[0].horizontal(|ui| {
                    if ui.checkbox(&mut sc.enabled, "").changed() {
                        *dirty = true;
                    }
                    // A long name must leave room for the buttons and the note after it.
                    let name = egui::WidgetText::from(&sc.name).into_galley(
                        ui,
                        Some(egui::TextWrapMode::Truncate),
                        (ui.available_width() - 190.0).max(60.0),
                        egui::TextStyle::Button,
                    );
                    if ui
                        .selectable_label(self.selected_screen_idx == idx, name)
                        .clicked()
                    {
                        self.selected_screen_idx = idx;
                        self.editing_screen = true;
                    }
                    if ui.small_button(Localizer::get("Ui_Duplicate")).clicked() {
                        dup_idx = Some(idx);
                    }
                    if ui.small_button("X").clicked() {
                        remove_idx = Some(idx);
                    }
                    if wireless_off && sc.enabled && sc.is_peripherals_only() {
                        note(ui, Localizer::get("Screens_Hidden"))
                            .on_hover_text(Localizer::get("Screens_PeripheralsOff"));
                    }
                });
            }
            if let Some(i) = dup_idx {
                let cloned = cfg.screens[i].duplicate();
                cfg.screens.insert(i + 1, cloned);
                self.selected_screen_idx = i + 1;
                *dirty = true;
            }
            if let Some(i) = remove_idx
                && cfg.screens.len() > 1
            {
                cfg.screens.remove(i);
                if i < self.selected_screen_idx {
                    self.selected_screen_idx -= 1;
                }
                self.selected_screen_idx = self.selected_screen_idx.min(cfg.screens.len() - 1);
                self.notify(Localizer::get("Toast_ScreenRemoved"));
                *dirty = true;
            }

            if let Some(screen) = cfg.screens.get_mut(self.selected_screen_idx) {
                cols[1].heading(Localizer::get("Ui_ScreenEditor"));
                *dirty |= switch(
                    &mut cols[1],
                    &mut cfg.pin_edited_screen,
                    Localizer::get("Ui_PinEdited"),
                )
                .on_hover_text(Localizer::get("Ui_PinEditedHint"))
                .changed();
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
                        .add_enabled(
                            !cfg.use_global_screen_duration,
                            egui::Slider::new(&mut screen.duration_seconds, 1..=60),
                        )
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
                        .add_enabled(
                            screen.layout.has_icons(),
                            egui::Checkbox::new(&mut screen.show_icons, Localizer::get("Ui_Icons")),
                        )
                        .changed()
                    {
                        *dirty = true;
                    }
                    if ui
                        .add_enabled(
                            screen.layout.has_dividers(),
                            egui::Checkbox::new(
                                &mut screen.show_dividers,
                                Localizer::get("Ui_Dividers"),
                            ),
                        )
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
                    screen.slots.push(WidgetSlotConfig::unused());
                }

                let is_laptop = self.snapshot.is_laptop;
                let is_offered = |m: MetricType| {
                    !(wireless_off && m.is_peripheral())
                        && (is_laptop || m != MetricType::BatteryPercent)
                };
                for (s_idx, slot) in screen.slots.iter_mut().take(req).enumerate() {
                    cols[1].separator();
                    let slot_idx_str = (s_idx + 1).to_string();
                    *dirty |= switch(
                        &mut cols[1],
                        &mut slot.enabled,
                        Localizer::format("Screen_SlotHeader", &[&slot_idx_str]),
                    )
                    .changed();
                    if !slot.enabled {
                        continue;
                    }
                    let before = slot.primary_metric;
                    egui::ComboBox::from_id_salt(("prim", s_idx))
                        .selected_text(MetricCatalog::get(before).display_name())
                        .show_ui(&mut cols[1], |ui| {
                            for m in MetricCatalog::ALL {
                                let current = slot.primary_metric == m.metric_type;
                                if !is_offered(m.metric_type) && !current {
                                    continue;
                                }
                                if ui.selectable_label(current, m.display_name()).clicked()
                                    && !current
                                {
                                    slot.set_primary_metric(m.metric_type);
                                    *dirty = true;
                                }
                            }
                        });
                    // Only the options that change something for this metric and layout follow.
                    if slot.primary_metric == MetricType::None {
                        continue;
                    }
                    // Other custom sensors than a load have no percentage.
                    let is_load = slot.primary_metric != MetricType::CustomSensor
                        || all_sensors
                            .iter()
                            .find(|s| Some(&s.identifier) == slot.custom_sensor_id.as_ref())
                            .is_none_or(|s| {
                                ["Load", "Level", "Control"].contains(&s.sensor_type.as_str())
                            });
                    let has_bar_option = is_load && slot.can_choose_bar(screen.layout);
                    let is_graph = screen.layout == LayoutTemplate::Sparkline;
                    let has_graph = is_graph && !slot.primary_metric.is_clock();
                    let shows_secondary = slot.shows_secondary(screen.layout)
                        || (screen.layout == LayoutTemplate::HeroSingle && !is_load);
                    let goes = slot
                        .primary_metric
                        .goes_with(slot.secondary_metric, screen.layout);
                    let secondary = if shows_secondary && goes {
                        slot.secondary_metric
                    } else {
                        MetricType::None
                    };
                    if shows_secondary {
                        egui::ComboBox::from_id_salt(("sec", s_idx))
                            .selected_text(MetricCatalog::get(secondary).display_name())
                            .show_ui(&mut cols[1], |ui| {
                                for m in MetricCatalog::ALL {
                                    let metric = m.metric_type;
                                    if !slot.primary_metric.goes_with(metric, screen.layout)
                                        || !(is_offered(metric) || slot.secondary_metric == metric)
                                    {
                                        continue;
                                    }
                                    *dirty |= ui
                                        .selectable_value(
                                            &mut slot.secondary_metric,
                                            m.metric_type,
                                            m.display_name(),
                                        )
                                        .changed();
                                }
                            });
                    }
                    if wireless_off {
                        let used = [slot.primary_metric, secondary];
                        if used.iter().any(|m| m.is_peripheral()) {
                            note(&mut cols[1], Localizer::get("Slot_PeripheralsOff"));
                        }
                        if !used
                            .iter()
                            .any(|m| *m != MetricType::None && !m.is_peripheral())
                        {
                            continue;
                        }
                    }
                    let without_reading: Vec<_> = [slot.primary_metric, secondary]
                        .into_iter()
                        .filter(|m| self.snapshot.missing_metrics.contains(m))
                        .filter(|m| !(wireless_off && m.is_peripheral()))
                        .map(|m| MetricCatalog::get(m).display_name())
                        .collect();
                    if !without_reading.is_empty() {
                        note(
                            &mut cols[1],
                            Localizer::format("Slot_NoReading", &[&without_reading.join(", ")]),
                        );
                    }
                    let needs_source =
                        |m: MetricType| m.needs_source() && !(wireless_off && m.is_peripheral());
                    if needs_source(slot.primary_metric) || needs_source(secondary) {
                        *dirty |=
                            pick_slot_source(&mut cols[1], s_idx, slot, all_sensors, peripherals);
                    }
                    if is_graph && !has_graph {
                        note(&mut cols[1], Localizer::get("Slot_NoGraph"));
                    }
                    let decimals = [slot.primary_metric, secondary]
                        .into_iter()
                        .filter_map(MetricType::decimals)
                        .reduce(|a, b| *a.start().min(b.start())..=*a.end().max(b.end()));
                    cols[1].horizontal(|ui| {
                        ui.label(Localizer::get("Slot_Label"));
                        let mut label = slot.custom_label.clone().unwrap_or_default();
                        if ui
                            .add(
                                egui::TextEdit::singleline(&mut label)
                                    .char_limit(screen.layout.label_chars())
                                    .desired_width(80.0),
                            )
                            .changed()
                        {
                            slot.custom_label = (!label.trim().is_empty()).then_some(label);
                            *dirty = true;
                        }
                        if let Some(decimals) = decimals {
                            ui.label(Localizer::get("Slot_Decimals"));
                            let current = slot.decimal_places.max(*decimals.start());
                            for digits in decimals {
                                if ui
                                    .selectable_label(current == digits, digits.to_string())
                                    .clicked()
                                    && current != digits
                                {
                                    slot.decimal_places = digits;
                                    *dirty = true;
                                }
                            }
                        }
                    });
                    if has_bar_option {
                        *dirty |= cols[1]
                            .checkbox(
                                &mut slot.show_progress_bar,
                                Localizer::get("Ui_ProgressBar"),
                            )
                            .changed();
                    }
                    if has_graph {
                        egui::ComboBox::from_id_salt(("spark", s_idx))
                            .selected_text(Localizer::get(&format!(
                                "SparklineStyle_{:?}",
                                slot.sparkline_style
                            )))
                            .show_ui(&mut cols[1], |ui| {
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
        let wireless_on = cfg.peripherals.enabled;
        ui.add_enabled_ui(wireless_on, |ui| {
            *dirty |= switch(
                ui,
                &mut cfg.pill_widget.enabled,
                Localizer::get("Pill_Enable"),
            )
            .changed();
        });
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
            if !cfg.peripherals.enabled {
                ui.label(Localizer::get("Pill_PeripheralsOff"));
            } else if preview.segments.is_empty() {
                ui.label(Localizer::get("Pill_NoDevices"));
            }
        });

        ui.add_space(8.0);
        let p = &mut cfg.pill_widget;
        if !p.enabled || !wireless_on {
            ui.disable();
        }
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
            .add_enabled(
                p.show_dpi,
                egui::Checkbox::new(
                    &mut p.show_polling_rate,
                    Localizer::get("Pill_ShowPollingRate"),
                ),
            )
            .changed();
        *dirty |= ui
            .checkbox(&mut p.hide_offline, Localizer::get("Pill_HideOffline"))
            .changed();
        *dirty |= ui
            .checkbox(&mut p.dim_asleep, Localizer::get("Pill_DimAsleep"))
            .changed();
        *dirty |= ui
            .add_enabled(
                p.show_dpi,
                egui::Checkbox::new(
                    &mut p.flash_on_dpi_change,
                    Localizer::get("Pill_FlashOnDpi"),
                ),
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

        *dirty |= pick_theme(ui, "Pill_Theme", &mut p.theme);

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
        ui.add_space(6.0);
        *dirty |= switch(
            ui,
            &mut cfg.peripherals.enabled,
            Localizer::get("Peripherals_Enable"),
        )
        .changed();
        ui.label(Localizer::get("Peripherals_Hint"));
        ui.add_space(6.0);
        if !cfg.peripherals.enabled {
            ui.disable();
        }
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

        if !cfg.peripherals.enabled {
            return;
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
        let unit = cfg.temperature_unit;
        let alert = &mut cfg.temperature_alert;
        for (threshold_c, label) in [
            (&mut alert.cpu_temp_threshold_c, "Alerts_CpuThreshold"),
            (&mut alert.gpu_temp_threshold_c, "Alerts_GpuThreshold"),
        ] {
            let mut shown = unit.from_celsius(*threshold_c);
            let range = unit.from_celsius(40.0)..=unit.from_celsius(115.0);
            if ui
                .add_enabled(
                    alert.enabled,
                    egui::Slider::new(&mut shown, range)
                        .step_by(1.0)
                        .text(Localizer::format(label, &[unit.symbol()])),
                )
                .changed()
            {
                *threshold_c = unit.to_celsius(shown);
                *dirty = true;
            }
        }
        // Both kinds of alerts are drawn in the same way.
        let any_alert =
            cfg.temperature_alert.enabled || (cfg.battery_alert.enabled && cfg.peripherals.enabled);
        for (value, label) in [
            (&mut cfg.temperature_alert.flash_invert, "Alerts_Flash"),
            (
                &mut cfg.temperature_alert.override_active_screen,
                "Alerts_Override",
            ),
        ] {
            *dirty |= ui
                .add_enabled(any_alert, egui::Checkbox::new(value, Localizer::get(label)))
                .changed();
        }

        let show = |temp_c: Option<f32>| {
            temp_c
                .map(|t| format!("{:.1}{}", unit.from_celsius(f64::from(t)), unit.symbol()))
                .unwrap_or_else(|| "--".to_string())
        };
        let (cpu_str, gpu_str) = (show(cpu_temp_c), show(gpu_temp_c));
        ui.label(format!("CPU: {cpu_str} | GPU: {gpu_str}"));

        if ui.button(Localizer::get("Alerts_Test")).clicked() {
            self.send_command(IpcCommand::TriggerTestAlert);
        }

        ui.separator();
        ui.heading(Localizer::get("Alerts_BatterySection"));
        if !cfg.peripherals.enabled {
            ui.label(Localizer::get("Alerts_PeripheralsOff"));
            ui.disable();
        }
        *dirty |= ui
            .checkbox(
                &mut cfg.battery_alert.enabled,
                Localizer::get("Alerts_BatteryEnable"),
            )
            .changed();
        *dirty |= ui
            .add_enabled(
                cfg.battery_alert.enabled,
                egui::Slider::new(&mut cfg.battery_alert.default_threshold_percent, 5..=40)
                    .text(Localizer::get("Alerts_BatteryThreshold")),
            )
            .changed();
    }

    fn render_sensors_tab(&mut self, ui: &mut egui::Ui, all_sensors: &[SensorInfo]) {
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
                        self.notify(Localizer::format("Toast_Copied", &[&s.identifier]));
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
        egui::ComboBox::from_label("Language / Jazyk / Sprache / Język / Мова")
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

        *dirty |= pick_theme(ui, "Ui_AppTheme", &mut cfg.app_theme);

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
            .add_enabled(
                cfg.enable_pixel_shift,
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
            *dirty |= pick_optional(
                ui,
                Localizer::get("Settings_Gpu"),
                Localizer::get("Ui_GpuAutoDiscrete"),
                gpu_devices,
                &mut cfg.selected_gpu_name,
            );
        }
        *dirty |= pick_optional(
            ui,
            Localizer::get("Settings_NetworkInterface"),
            Localizer::get("Ui_Auto"),
            &self.snapshot.network_interfaces,
            &mut cfg.selected_network_interface,
        );
        *dirty |= pick_optional(
            ui,
            Localizer::get("Settings_Drive"),
            Localizer::get("Ui_Auto"),
            &self.snapshot.storage_drives,
            &mut cfg.selected_storage_drive,
        );

        *dirty |= ui
            .checkbox(
                &mut cfg.use_global_screen_duration,
                Localizer::get("Settings_UseGlobalDuration"),
            )
            .changed();
        if cfg.use_global_screen_duration {
            *dirty |= ui
                .add(
                    egui::Slider::new(&mut cfg.global_screen_duration_seconds, 1..=60)
                        .text(Localizer::get("Ui_DurationSeconds")),
                )
                .changed();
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
                        self.notify_error(err);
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
                    self.notify(if cfg.start_with_windows_elevated {
                        Localizer::get("Toast_ElevatedOn")
                    } else {
                        Localizer::get("Toast_ElevatedOff")
                    });
                }
                Err(err) => {
                    cfg.start_with_windows_elevated = windows_sys::is_elevated_startup_enabled();
                    self.notify_error(err);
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
        if !UPDATES_ENABLED {
            ui.label(Localizer::get("Updater_Disabled"));
            return;
        }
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
        let pal = Palette::of(ui.visuals());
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
                    ui.colored_label(pal.success, Localizer::get("Updater_UpToDate"));
                }
                UpdateStatus::Available(rel) => {
                    ui.colored_label(
                        pal.info,
                        Localizer::format("Updater_AvailableBanner", &[&rel.version]),
                    );
                    if ui.button(Localizer::get("Updater_UpdateNow")).clicked() {
                        self.send_command(IpcCommand::DownloadAndInstallUpdate);
                    }
                }
                UpdateStatus::Error(err) => {
                    ui.colored_label(pal.error, Localizer::format("Updater_Error", &[err]));
                }
                _ => {}
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Key, Modifiers, PointerButton, Pos2, Shape};

    /// The language is shared by the whole process, so these tests take turns.
    static TURN: Mutex<()> = Mutex::new(());

    /// Runs the editor without a window, a daemon or a settings file.
    struct Harness {
        ctx: egui::Context,
        app: RustyEditorApp,
        time: f64,
        texts: Vec<(String, Pos2)>,
        /// Where each text is, together with the area it may be drawn in.
        rects: Vec<(String, egui::Rect, egui::Rect)>,
        size: egui::Vec2,
        _turn: std::sync::MutexGuard<'static, ()>,
    }

    impl Harness {
        fn new() -> Self {
            let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
            let mut config = ConfigPresets::create_default();
            ConfigService::normalize(&mut config);
            let snapshot = EditorSnapshot {
                config,
                config_rev: 1,
                config_save_error: None,
                peripherals: Vec::new(),
                gamesense_state: "Connected".to_string(),
                gamesense_error: None,
                oled_width: 128,
                oled_height: 40,
                oled_packed_bytes: vec![0; 640],
                active_screen_name: String::new(),
                device_display_name: String::new(),
                seconds_remaining: 5.0,
                is_paused: false,
                cpu_temp_c: None,
                gpu_temp_c: None,
                gpu_devices: Vec::new(),
                network_interfaces: vec!["Ethernet".to_string()],
                storage_drives: Vec::new(),
                all_sensors: vec![SensorInfo {
                    identifier: "/gpu/fan/rpm".to_string(),
                    hardware_name: "Arc".to_string(),
                    hardware_type: "GpuIntel".to_string(),
                    sensor_name: "GPU Fan".to_string(),
                    sensor_type: "Fan".to_string(),
                    value: Some(1000.0),
                    unit: "RPM".to_string(),
                }],
                missing_metrics: Vec::new(),
                is_laptop: false,
                is_admin: true,
                pawnio_installed: true,
                pawnio_bundled: true,
                daemon_quitting: false,
                focus_requested: false,
                app_version: String::new(),
                install_mode: InstallMode::Portable,
                update_status: UpdateStatus::Idle,
                release_signing_enforced: false,
            };
            let ctx = egui::Context::default();
            theme::install(&ctx);
            let client = IpcClient::new(0, String::new());
            let mut harness = Self {
                ctx,
                app: RustyEditorApp::new(client, snapshot),
                time: 0.0,
                texts: Vec::new(),
                rects: Vec::new(),
                size: egui::vec2(1040.0, 1400.0),
                _turn: turn,
            };
            harness.frame(Vec::new());
            harness.frame(Vec::new());
            harness
        }

        fn frame(&mut self, events: Vec<Event>) {
            fn collect(shape: &Shape, out: &mut Vec<(String, egui::Rect)>) {
                match shape {
                    Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
                    Shape::Text(t) => out.push((
                        t.galley.text().to_string(),
                        t.galley.rect.translate(t.pos.to_vec2()),
                    )),
                    _ => {}
                }
            }
            self.time += 0.1;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, self.size)),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let app = &mut self.app;
            let output = self.ctx.run(input, |ctx| {
                eframe::App::update(app, ctx, &mut eframe::Frame::_new_kittest());
            });
            self.texts.clear();
            self.rects.clear();
            for clipped in &output.shapes {
                let mut found = Vec::new();
                collect(&clipped.shape, &mut found);
                for (text, rect) in found {
                    self.texts.push((text.clone(), rect.center()));
                    self.rects.push((text, rect, clipped.clip_rect));
                }
            }
        }

        fn button(&mut self, pos: Pos2, pressed: bool) {
            self.frame(vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }

        fn click_at(&mut self, pos: Pos2) {
            self.frame(vec![Event::PointerMoved(pos)]);
            self.button(pos, true);
            self.button(pos, false);
            self.frame(Vec::new());
        }

        fn find(&self, text: &str) -> Pos2 {
            self.texts
                .iter()
                .find(|(t, _)| t == text)
                .unwrap_or_else(|| panic!("no '{text}' in {:?}", self.texts))
                .1
        }

        fn count(&self, text: &str) -> usize {
            self.texts.iter().filter(|(t, _)| t == text).count()
        }

        fn click(&mut self, text: &str) {
            self.click_at(self.find(text));
        }

        fn undo(&mut self) {
            self.click(&format!("↩ {}", Localizer::get("Ui_Undo")));
        }

        fn names(&self) -> Vec<String> {
            self.app
                .cfg
                .screens
                .iter()
                .map(|s| s.name.clone())
                .collect()
        }
    }

    #[test]
    fn a_deleted_screen_comes_back_with_undo() {
        let mut h = Harness::new();
        let before = h.names();
        h.click("X");
        assert_eq!(h.names(), before[1..]);
        h.find(&Localizer::get("Toast_ScreenRemoved"));
        h.undo();
        assert_eq!(h.names(), before);
        assert!(h.app.undo.is_empty());

        // The same with a preset and the keyboard shortcut.
        h.click(&Localizer::get("Preset_None"));
        h.click(&Localizer::get("Ui_PresetGrid"));
        assert_ne!(h.names(), before);
        h.frame(vec![Event::Key {
            key: Key::Z,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        }]);
        assert_eq!(h.names(), before);
    }

    #[test]
    fn a_drag_and_a_typed_name_are_one_undo_step_each() {
        let mut h = Harness::new();
        let (name, secs) = (h.names()[0].clone(), h.app.cfg.screens[0].duration_seconds);

        let start = h.find(&Localizer::get("Ui_DurationSeconds")) + egui::vec2(90.0, 0.0);
        h.frame(vec![Event::PointerMoved(start)]);
        h.button(start, true);
        let mut seen = Vec::new();
        for dx in [10.0, 20.0, 30.0] {
            h.frame(vec![Event::PointerMoved(start + egui::vec2(dx, 0.0))]);
            seen.push(h.app.cfg.screens[0].duration_seconds);
        }
        h.button(start + egui::vec2(30.0, 0.0), false);
        assert!(seen[0] < seen[1] && seen[1] < seen[2], "{seen:?}");

        let field = h.find(&Localizer::get("Ui_Name")) + egui::vec2(120.0, 0.0);
        h.click_at(field);
        for c in ["1", "2", "3"] {
            h.frame(vec![Event::Text(c.to_string())]);
        }
        assert_eq!(h.names()[0], format!("{name}123"));

        h.undo();
        assert_eq!(h.names()[0], name);
        assert_eq!(h.app.cfg.screens[0].duration_seconds, seen[2]);
        h.undo();
        assert_eq!(h.app.cfg.screens[0].duration_seconds, secs);
        assert!(h.app.undo.is_empty());
    }

    #[test]
    fn the_edited_screen_is_pinned_until_the_tab_is_left() {
        let mut h = Harness::new();
        assert_eq!(h.app.pinned_screen, None);
        let second = h.names()[1].clone();
        h.click(&second);
        let id = h.app.cfg.screens[1].id.clone();
        assert_eq!(h.app.pinned_screen, Some(id.clone()));
        h.click(&Localizer::get("Ui_PinEdited"));
        assert_eq!(h.app.pinned_screen, None);
        h.click(&Localizer::get("Ui_PinEdited"));
        assert_eq!(h.app.pinned_screen, Some(id));
        h.click(&Localizer::get("Tab_Settings"));
        assert_eq!(h.app.pinned_screen, None);
    }

    #[test]
    fn the_window_takes_the_chosen_theme_at_once() {
        let mut h = Harness::new();
        h.click(&Localizer::get("Tab_Settings"));
        for (name, dark) in [("Ui_ThemeDarkSteel", true), ("Ui_ThemeLight", false)] {
            h.click(&Localizer::get(name));
            h.frame(Vec::new());
            assert_eq!(h.ctx.style().visuals.dark_mode, dark, "{name}");
        }
        h.click(&Localizer::get("Ui_ThemeAuto"));
        assert_eq!(h.app.cfg.app_theme, PillTheme::AutoWindows);
    }

    #[test]
    fn a_clock_is_not_offered_a_progress_bar_or_decimals() {
        let mut h = Harness::new();
        let bar = Localizer::get("Ui_ProgressBar");
        let decimals = Localizer::get("Slot_Decimals");
        h.app.cfg.screens[0].layout = LayoutTemplate::HeroSingle;
        h.frame(Vec::new());
        assert_eq!((h.count(&bar), h.count(&decimals)), (1, 1));
        let slot = &mut h.app.cfg.screens[0].slots[0];
        slot.set_primary_metric(MetricType::ClockTime);
        slot.secondary_metric = MetricType::None;
        h.frame(Vec::new());
        assert_eq!((h.count(&bar), h.count(&decimals)), (0, 0));
    }

    #[test]
    fn a_preset_can_be_saved_changed_chosen_and_deleted() {
        let mut h = Harness::new();
        let before = h.names();
        h.click(&Localizer::get("Preset_SaveAs"));
        h.frame(Vec::new());
        h.frame(vec![Event::Text("Gaming".to_string())]);
        h.click(&Localizer::get("Preset_Save"));
        assert_eq!(h.app.cfg.active_preset.as_deref(), Some("Gaming"));

        h.click("X");
        assert_eq!(h.names(), before[1..]);
        h.click(&Localizer::format("Preset_Modified", &["Gaming"]));
        h.click("Gaming");
        assert_eq!(h.names(), before);
        h.find("Gaming");

        h.click(&Localizer::get("Preset_Delete"));
        assert!(h.app.cfg.presets.is_empty());
        h.undo();
        assert_eq!(h.app.cfg.presets.len(), 1);
        assert_eq!(h.app.cfg.active_preset.as_deref(), Some("Gaming"));
        h.undo();
        assert_eq!(h.names(), before[1..]);
    }

    /// In the smallest window, in every language: nothing leaves it or covers something else.
    #[test]
    fn texts_do_not_overlap_or_leave_the_window() {
        let mut problems = Vec::new();
        let mut h = Harness::new();
        h.size = egui::vec2(840.0, 2400.0);
        h.app.cfg.peripherals.enabled = false;
        h.app.cfg.save_preset("Gaming");
        h.app.cfg.screens[0].layout = LayoutTemplate::ProgressBars;
        h.app.cfg.screens[0].slots[0].primary_metric = MetricType::MouseDpi;
        h.app.cfg.screens[2].name = "Ш".repeat(60);
        h.app.cfg.screens[2].name_key = None;
        let before = Localizer::current_language();
        for lang in AppLanguage::ALL {
            Localizer::set_language(lang);
            h.app.cfg.language = Some(lang.code().to_string());
            localize_screen_names(&mut h.app.cfg);
            for tab in [
                ActiveTab::Screens,
                ActiveTab::PillWidget,
                ActiveTab::Peripherals,
                ActiveTab::Alerts,
                ActiveTab::Sensors,
                ActiveTab::Settings,
            ] {
                h.app.tab = tab;
                h.frame(Vec::new());
                h.frame(Vec::new());
                let texts: Vec<_> = (h.rects.iter())
                    .filter(|(text, rect, clip)| !text.trim().is_empty() && clip.intersects(*rect))
                    .collect();
                for (i, (text, rect, _)) in texts.iter().enumerate() {
                    if rect.right() > h.size.x {
                        problems.push(format!("{lang:?} {tab:?}: '{text}' leaves the window"));
                    }
                    for (other, other_rect, _) in &texts[i + 1..] {
                        if rect.shrink(2.0).intersects(other_rect.shrink(2.0)) {
                            problems.push(format!("{lang:?} {tab:?}: '{text}' covers '{other}'"));
                        }
                    }
                }
            }
        }
        Localizer::set_language(before);
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    #[test]
    fn a_field_can_be_turned_off_and_keeps_its_settings() {
        let mut h = Harness::new();
        let label = Localizer::get("Slot_Label");
        let shown = h.count(&label);
        let metric = h.app.cfg.screens[0].slots[1].primary_metric;
        h.click(&Localizer::format("Screen_SlotHeader", &["2"]));
        let slot = &h.app.cfg.screens[0].slots[1];
        assert!(!slot.enabled);
        assert_eq!(slot.primary_metric, metric);
        assert_eq!(h.count(&label), shown - 1);
        h.undo();
        assert!(h.app.cfg.screens[0].slots[1].enabled);
    }

    #[test]
    fn main_switches_turn_the_peripherals_and_the_pill_off() {
        let mut h = Harness::new();
        let tab = Localizer::get("Tab_Peripherals");
        h.click(&tab);
        h.click(&Localizer::get("Peripherals_Enable"));
        assert!(!h.app.cfg.peripherals.enabled);
        // The other options are locked now.
        let bluetooth = h.app.cfg.peripherals.enable_bluetooth;
        h.click(&Localizer::get("Ui_Bluetooth"));
        assert_eq!(h.app.cfg.peripherals.enable_bluetooth, bluetooth);

        h.click(&Localizer::get("Tab_PillWidget"));
        h.find(&Localizer::get("Pill_PeripheralsOff"));
        let pill = h.app.cfg.pill_widget.enabled;
        h.click(&Localizer::get("Pill_Enable"));
        assert_eq!(h.app.cfg.pill_widget.enabled, pill);
        h.click(&Localizer::get("Tab_Screens"));
        h.find(&Localizer::get("Screens_Hidden"));
    }

    #[test]
    fn wireless_metrics_are_offered_only_while_the_devices_are_on() {
        let mut h = Harness::new();
        let note = Localizer::get("Slot_PeripheralsOff");
        let dpi = MetricCatalog::get(MetricType::MouseDpi).display_name();
        let cpu = MetricCatalog::get(MetricType::CpuLoad).display_name();
        let slot = &mut h.app.cfg.screens[0].slots[0];
        slot.primary_metric = MetricType::CpuLoad;
        slot.secondary_metric = MetricType::MouseDpi;
        h.frame(Vec::new());
        assert_eq!((h.count(&note), h.count(&dpi)), (0, 1));
        h.app.cfg.peripherals.enabled = false;
        h.frame(Vec::new());
        // Already chosen: still named, with a note. Another field does not offer it.
        assert_eq!((h.count(&note), h.count(&dpi)), (1, 1));
        h.app.cfg.screens[0].slots[0].secondary_metric = MetricType::None;
        h.frame(Vec::new());
        assert_eq!(h.count(&note), 0);
        h.click(&cpu);
        h.frame(Vec::new());
        assert_eq!(h.count(&dpi), 0);
    }

    #[test]
    fn a_battery_is_not_offered_to_a_pc_without_one() {
        let mut h = Harness::new();
        h.app.snapshot.missing_metrics = vec![MetricType::BatteryPercent];
        let battery = MetricCatalog::get(MetricType::BatteryPercent).display_name();
        let note = Localizer::format("Slot_NoReading", &[&battery]);
        h.app.cfg.screens[0].slots[0].primary_metric = MetricType::BatteryPercent;
        h.frame(Vec::new());
        assert_eq!((h.count(&battery), h.count(&note)), (1, 1));
        // The open list has the chosen one only.
        h.click(&battery);
        h.frame(Vec::new());
        let second = h.app.cfg.screens[0].slots[1].primary_metric;
        h.app.cfg.screens[0].slots[0].primary_metric = second;
        h.frame(Vec::new());
        assert_eq!((h.count(&battery), h.count(&note)), (0, 0));
    }

    #[test]
    fn a_screen_of_wireless_devices_is_not_pinned_while_those_are_off() {
        let mut h = Harness::new();
        let idx = (h.app.cfg.screens.iter())
            .position(|s| s.is_peripherals_only())
            .unwrap();
        let name = h.names()[idx].clone();
        h.click(&name);
        assert!(h.app.pinned_screen.is_some());
        h.app.cfg.peripherals.enabled = false;
        h.frame(Vec::new());
        assert_eq!(h.app.pinned_screen, None);
    }

    #[test]
    fn alert_thresholds_follow_the_temperature_unit() {
        let mut h = Harness::new();
        h.app.cfg.temperature_unit = TemperatureUnit::Fahrenheit;
        h.app.cfg.temperature_alert.cpu_temp_threshold_c = 90.0;
        h.app.snapshot.cpu_temp_c = Some(50.0);
        h.click(&Localizer::get("Tab_Alerts"));
        h.find(&Localizer::format("Alerts_CpuThreshold", &["°F"]));
        h.find("194");
        h.find("CPU: 122.0°F | GPU: --");
        assert_eq!(h.app.cfg.temperature_alert.cpu_temp_threshold_c, 90.0);
    }

    #[test]
    fn sensor_and_network_adapter_can_be_chosen() {
        let mut h = Harness::new();
        h.app.cfg.screens[0].slots[0].primary_metric = MetricType::CustomSensor;
        h.app.cfg.screens[0].slots[0].custom_sensor_id = None;
        h.frame(Vec::new());
        h.click("--");
        h.click("Arc · GPU Fan (Fan)");
        let slot = &h.app.cfg.screens[0].slots[0];
        assert_eq!(slot.custom_sensor_id.as_deref(), Some("/gpu/fan/rpm"));

        h.app.cfg.selected_network_interface = None;
        h.click(&Localizer::get("Tab_Settings"));
        let label = h.find(&Localizer::get("Settings_NetworkInterface"));
        let auto = Localizer::get("Ui_Auto");
        let combo = h
            .texts
            .iter()
            .find(|(t, p)| *t == auto && (p.y - label.y).abs() < 4.0)
            .expect("adapter combo box")
            .1;
        h.click_at(combo);
        h.click("Ethernet");
        let chosen = h.app.cfg.selected_network_interface.as_deref();
        assert_eq!(chosen, Some("Ethernet"));
    }

    /// The shortcut, installer, window and tray must all show the same icon.
    #[test]
    fn icon_file_matches_the_window_icon() {
        let ico = include_bytes!("../../../assets/app-icon.ico");
        let le32 = |o: usize| u32::from_le_bytes(ico[o..o + 4].try_into().unwrap()) as usize;
        let (rgba, width, _) = create_app_icon_rgba();
        let entry = (0..usize::from(ico[4]))
            .map(|i| 6 + i * 16)
            .find(|&e| u32::from(ico[e]) == width)
            .expect("icon has the window icon size");
        let (len, offset) = (le32(entry + 8), le32(entry + 12));
        let png = tiny_skia::Pixmap::decode_png(&ico[offset..offset + len]).unwrap();
        assert_eq!(png.data(), rgba.as_slice());
    }
}
