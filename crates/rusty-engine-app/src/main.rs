#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod gui;
mod ipc;
mod pill_renderer;
mod pill_window;
mod theme;
mod undo;
mod updater;
mod windows_sys;

use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{Duration as ChronoDuration, Utc};
use muda::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use rusty_engine_core::config::ConfigService;
use rusty_engine_core::gamesense::{GameSenseClient, GameSenseClientApi, GameSenseConnectionState};
use rusty_engine_core::hardware::MetricFormatter;
use rusty_engine_core::localization::Localizer;
use rusty_engine_core::peripherals::PeripheralState;
use rusty_engine_core::scheduler::{RenderedFrame, ScreenSchedulerService};
use rusty_engine_core::updater::{
    InstallMode, UPDATES_ENABLED, UpdateStatus, embedded_release_pubkey_hex, should_auto_check,
};
use rusty_engine_peripherals::PeripheralManager;
use rusty_engine_telemetry::TelemetryService;
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

use crate::ipc::{EditorSnapshot, IpcCommand, IpcResponse, IpcServerHandle};
use crate::pill_window::{PillCommand, spawn_pill_thread};
use crate::windows_sys::SingleInstanceGuard;

fn create_fallback_tray_icon() -> Icon {
    let (rgba, width, height) = gui::create_app_icon_rgba();
    Icon::from_rgba(rgba, width, height).expect("valid fallback tray icon")
}

fn parse_arg_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2)
        .find(|w| w[0].eq_ignore_ascii_case(flag))
        .map(|w| w[1].clone())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args
        .iter()
        .any(|a| a.eq_ignore_ascii_case("--apply-per-machine-update"))
    {
        let include_pre = args
            .iter()
            .any(|a| a.eq_ignore_ascii_case("--include-prereleases"));
        match updater::run_elevated_per_machine_update(include_pre) {
            Ok(updater::ElevatedUpdateOutcome::LaunchedInstaller) => return,
            Ok(updater::ElevatedUpdateOutcome::UpToDate) => {
                std::process::exit(updater::ELEVATED_UPDATE_UP_TO_DATE_EXIT_CODE);
            }
            Err(err) => {
                eprintln!("RustyEngine elevated update failed: {err}");
                std::process::exit(1);
            }
        }
    }

    if args
        .iter()
        .any(|a| a.eq_ignore_ascii_case("--apply-portable-update"))
    {
        let wait_pid = parse_arg_value(&args, "--wait-pid")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let target_dir = parse_arg_value(&args, "--target-dir").map(PathBuf::from);
        let source_dir = parse_arg_value(&args, "--source-dir").map(PathBuf::from);
        let staging_dir = parse_arg_value(&args, "--staging-dir").map(PathBuf::from);
        match (target_dir, source_dir) {
            (Some(target), Some(source)) => {
                if let Err(err) = updater::apply_portable_update_and_relaunch(
                    wait_pid,
                    &target,
                    &source,
                    staging_dir.as_deref(),
                ) {
                    eprintln!("RustyEngine portable update failed: {err}");
                    std::process::exit(1);
                }
            }
            _ => std::process::exit(1),
        }
        return;
    }

    if args
        .iter()
        .any(|a| a.eq_ignore_ascii_case("--install-elevated-task"))
    {
        if let Err(err) = windows_sys::set_elevated_startup_enabled(true) {
            eprintln!("RustyEngine: {err}");
            std::process::exit(1);
        }
        return;
    }
    if args
        .iter()
        .any(|a| a.eq_ignore_ascii_case("--remove-elevated-task"))
    {
        if let Err(err) = windows_sys::set_elevated_startup_enabled(false) {
            eprintln!("RustyEngine: {err}");
            std::process::exit(1);
        }
        return;
    }

    // Short-lived child process mode for the egui editor:
    // Allows unlimited re-opens (winit single-EventLoop limit) and frees 100% of GPU/OpenGL RAM on close.
    if args.iter().any(|a| a.eq_ignore_ascii_case("--editor")) {
        let port = parse_arg_value(&args, "--ipc-port")
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        let token = std::env::var("RUSTY_ENGINE_IPC_TOKEN")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| parse_arg_value(&args, "--ipc-token"))
            .unwrap_or_default();
        if port != 0 && !token.is_empty() {
            gui::run_editor_client(port, token);
        }
        return;
    }

    let start_minimized_arg = args.iter().any(|a| a.eq_ignore_ascii_case("--minimized"));
    let cleanup_update_dir = parse_arg_value(&args, "--cleanup-update-dir").map(PathBuf::from);
    let is_elevated = windows_sys::is_running_as_administrator();

    let Some(guard) = SingleInstanceGuard::try_acquire(is_elevated, !start_minimized_arg) else {
        return;
    };

    // Clean up any post-update staging directory (strictly validated) and stale >24h update dirs.
    updater::cleanup_stale_update_dirs(cleanup_update_dir.as_deref());

    let install_mode = updater::detect_install_mode();
    let release_signing_enforced = embedded_release_pubkey_hex().is_some();

    let config_service = Arc::new(ConfigService::new(None));
    let mut initial_config = config_service.load();
    Localizer::set_language_opt(initial_config.language.as_deref());
    initial_config.start_with_windows = windows_sys::is_startup_enabled();
    initial_config.start_with_windows_elevated = windows_sys::is_elevated_startup_enabled();

    let start_minimized = start_minimized_arg || initial_config.start_minimized_to_tray;

    let config = Arc::new(Mutex::new(initial_config.clone()));
    let peripherals: Arc<Mutex<Vec<PeripheralState>>> = Arc::new(Mutex::new(Vec::new()));
    let peripheral_manager = Arc::new(PeripheralManager::new(None));
    let telemetry = TelemetryService::new(Arc::clone(&peripherals));
    let gamesense = GameSenseClient::new();
    let scheduler = Arc::new(ScreenSchedulerService::new(
        telemetry,
        gamesense,
        initial_config,
    ));
    let last_frame: Arc<Mutex<Option<RenderedFrame>>> = Arc::new(Mutex::new(None));
    let pill_dirty = Arc::new(AtomicU64::new(1));
    let running = Arc::new(AtomicBool::new(true));
    let open_editor_requested = Arc::new(AtomicBool::new(!start_minimized));
    let editor_focus_requested = Arc::new(AtomicBool::new(false));
    let pawnio_bundled = windows_sys::is_pawnio_bundled();
    let update_status: Arc<Mutex<UpdateStatus>> = Arc::new(Mutex::new(UpdateStatus::Idle));
    let update_cancel = Arc::new(AtomicBool::new(false));
    let update_busy = Arc::new(AtomicBool::new(false));
    let updater_worker: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> =
        Arc::new(Mutex::new(None));
    let auto_check_backoff_until: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));

    // 1. Background Peripheral Worker Thread (HID 2.4 GHz + Bluetooth + Controllers + Sleep Cache)
    let periph_handle = {
        let cfg = Arc::clone(&config);
        let mgr = Arc::clone(&peripheral_manager);
        let store = Arc::clone(&peripherals);
        let dirty = Arc::clone(&pill_dirty);
        let run = Arc::clone(&running);
        std::thread::Builder::new()
            .name("rusty-peripherals".to_string())
            .spawn(move || {
                let mut was_enabled = false;
                while run.load(Ordering::Relaxed) {
                    let p_cfg = cfg
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .peripherals
                        .clone();
                    // Look for everything at once after the start and after switching it on.
                    let list = mgr.poll_once(&p_cfg, !was_enabled);
                    was_enabled = p_cfg.enabled;
                    if let Ok(mut g) = store.lock() {
                        *g = list;
                        dirty.fetch_add(1, Ordering::Relaxed);
                    }
                    // Responsive loop (2s) so Incott 8K passive DPI & battery frames update rapidly
                    for _ in 0..20 {
                        if !run.load(Ordering::Relaxed) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
                mgr.flush_cache();
            })
            .expect("spawn peripheral worker")
    };

    // 2. Background OLED Scheduler & Telemetry Thread
    let sched_handle = {
        let cfg = Arc::clone(&config);
        let sched = Arc::clone(&scheduler);
        let lf = Arc::clone(&last_frame);
        let run = Arc::clone(&running);
        std::thread::Builder::new()
            .name("rusty-oled-scheduler".to_string())
            .spawn(move || {
                while run.load(Ordering::Relaxed) {
                    let frame = sched.step_once(Utc::now());
                    if let Ok(mut g) = lf.lock() {
                        *g = Some(frame);
                    }
                    let interval_ms = cfg
                        .lock()
                        .map(|c| c.refresh_interval_ms.clamp(250, 5000))
                        .unwrap_or(1000);
                    let steps = (interval_ms / 100).max(1);
                    for _ in 0..steps {
                        if !run.load(Ordering::Relaxed) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
                sched.gamesense().stop_game();
            })
            .expect("spawn scheduler worker")
    };

    // 3. Single shared debounced config saver (prevents concurrent .tmp collisions, stale overwrites,
    //    and blocking disk I/O in WndProc, IPC, or tray menu handlers). Always saves the LATEST config
    //    and is cleanly flushed & joined on exit.
    let config_rev = Arc::new(AtomicU64::new(1));
    let (save_tx_raw, save_rx) = std::sync::mpsc::channel::<()>();
    let config_save_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let save_tx: Arc<Mutex<Option<std::sync::mpsc::Sender<()>>>> =
        Arc::new(Mutex::new(Some(save_tx_raw)));
    let saver_handle = {
        let cfg = Arc::clone(&config);
        let cfg_svc = Arc::clone(&config_service);
        let save_error = Arc::clone(&config_save_error);
        std::thread::Builder::new()
            .name("rusty-config-saver".to_string())
            .spawn(move || {
                while save_rx.recv().is_ok() {
                    while save_rx.recv_timeout(Duration::from_millis(250)).is_ok() {}
                    let latest = cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let error = cfg_svc.save(&latest).err().map(|e| e.to_string());
                    *save_error.lock().unwrap_or_else(|e| e.into_inner()) = error;
                }
            })
            .expect("spawn config saver worker")
    };
    let request_config_save = {
        let save_tx = Arc::clone(&save_tx);
        Arc::new(move || {
            if let Ok(guard) = save_tx.lock()
                && let Some(tx) = guard.as_ref()
            {
                let _ = tx.send(());
            }
        })
    };

    // 4. Background Native Win32 Floating Pill Widget Thread
    let pill_callback: pill_window::PillCallback = {
        let cfg = Arc::clone(&config);
        let rev = Arc::clone(&config_rev);
        let sched = Arc::clone(&scheduler);
        let dirty = Arc::clone(&pill_dirty);
        let open_flag = Arc::clone(&open_editor_requested);
        let queue_save = Arc::clone(&request_config_save);
        Arc::new(move |cmd| match cmd {
            PillCommand::OpenEditor => open_flag.store(true, Ordering::Relaxed),
            PillCommand::ToggleLock => {
                if let Ok(mut c) = cfg.lock() {
                    c.pill_widget.lock_position = !c.pill_widget.lock_position;
                    let snap = c.clone();
                    rev.fetch_add(1, Ordering::AcqRel);
                    drop(c);
                    sched.update_config(snap);
                    queue_save();
                    dirty.fetch_add(1, Ordering::Relaxed);
                }
            }
            PillCommand::ToggleClickThrough => {
                if let Ok(mut c) = cfg.lock() {
                    c.pill_widget.click_through = !c.pill_widget.click_through;
                    let snap = c.clone();
                    rev.fetch_add(1, Ordering::AcqRel);
                    drop(c);
                    sched.update_config(snap);
                    queue_save();
                    dirty.fetch_add(1, Ordering::Relaxed);
                }
            }
            PillCommand::HidePill => {
                if let Ok(mut c) = cfg.lock() {
                    c.pill_widget.enabled = false;
                    let snap = c.clone();
                    rev.fetch_add(1, Ordering::AcqRel);
                    drop(c);
                    sched.update_config(snap);
                    queue_save();
                    dirty.fetch_add(1, Ordering::Relaxed);
                }
            }
            PillCommand::PositionChanged(x, y) => {
                if let Ok(mut c) = cfg.lock() {
                    c.pill_widget.pos_x = Some(x);
                    c.pill_widget.pos_y = Some(y);
                    let snap = c.clone();
                    rev.fetch_add(1, Ordering::AcqRel);
                    drop(c);
                    sched.update_config(snap);
                    queue_save();
                    dirty.fetch_add(1, Ordering::Relaxed);
                }
            }
        })
    };
    let pill_handle = spawn_pill_thread(
        Arc::clone(&config),
        Arc::clone(&peripherals),
        Arc::clone(&pill_dirty),
        Arc::clone(&running),
        pill_callback,
    );

    // 5. One-shot updater task launchers (0 persistent threads, 0 B idle RAM)
    struct BusyGuard(Arc<AtomicBool>);
    impl BusyGuard {
        fn release(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    impl Drop for BusyGuard {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }

    let spawn_update_check = {
        let cfg = Arc::clone(&config);
        let rev = Arc::clone(&config_rev);
        let status = Arc::clone(&update_status);
        let cancel = Arc::clone(&update_cancel);
        let busy = Arc::clone(&update_busy);
        let worker = Arc::clone(&updater_worker);
        let backoff = Arc::clone(&auto_check_backoff_until);
        let queue_save = Arc::clone(&request_config_save);
        Arc::new(move |manual: bool| {
            if !UPDATES_ENABLED {
                return;
            }
            if busy
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return;
            }
            let mut busy_guard = BusyGuard(Arc::clone(&busy));
            cancel.store(false, Ordering::Relaxed);
            if manual && let Ok(mut b) = backoff.lock() {
                *b = None;
            }
            let prev_available = {
                let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
                let prev = st.available_release().cloned();
                if manual || prev.is_none() {
                    *st = UpdateStatus::Checking;
                }
                prev
            };
            let (include_pre, etag, skipped) = {
                let g = cfg.lock().unwrap_or_else(|e| e.into_inner());
                (
                    g.updater.include_prereleases,
                    if manual {
                        None
                    } else {
                        g.updater.last_etag.clone()
                    },
                    g.updater.skipped_version.clone(),
                )
            };
            let cfg_c = Arc::clone(&cfg);
            let rev_c = Arc::clone(&rev);
            let status_c = Arc::clone(&status);
            let cancel_c = Arc::clone(&cancel);
            let backoff_c = Arc::clone(&backoff);
            let save_c = Arc::clone(&queue_save);
            let mut worker_slot = worker.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev_handle) = worker_slot.take() {
                let _ = prev_handle.join();
            }
            match std::thread::Builder::new()
                .name("rusty-update-check".to_string())
                .spawn(move || {
                    let res = updater::check_for_updates(
                        install_mode,
                        include_pre,
                        etag.as_deref(),
                        skipped.as_deref(),
                        manual,
                        &cancel_c,
                    );
                    let now_iso = Utc::now().to_rfc3339();
                    match res {
                        Ok(updater::CheckOutcome::NotModified) => {
                            if let Ok(mut b) = backoff_c.lock() {
                                *b = None;
                            }
                            if let Ok(mut c) = cfg_c.lock() {
                                c.updater.last_checked_utc = Some(now_iso);
                                rev_c.fetch_add(1, Ordering::AcqRel);
                            }
                            save_c();
                            if let Ok(mut st) = status_c.lock() {
                                *st = match prev_available {
                                    Some(rel) if !manual => UpdateStatus::Available(Box::new(rel)),
                                    _ => UpdateStatus::UpToDate,
                                };
                                busy_guard.release();
                            }
                        }
                        Ok(updater::CheckOutcome::UpToDate { etag }) => {
                            if let Ok(mut b) = backoff_c.lock() {
                                *b = None;
                            }
                            if let Ok(mut c) = cfg_c.lock() {
                                c.updater.last_checked_utc = Some(now_iso);
                                // M1: only store ETag if prerelease channel hasn't toggled mid-flight.
                                if etag.is_some() && c.updater.include_prereleases == include_pre {
                                    c.updater.last_etag = etag;
                                }
                                rev_c.fetch_add(1, Ordering::AcqRel);
                            }
                            save_c();
                            if let Ok(mut st) = status_c.lock() {
                                *st = UpdateStatus::UpToDate;
                                busy_guard.release();
                            }
                        }
                        Ok(updater::CheckOutcome::Available { release }) => {
                            if let Ok(mut b) = backoff_c.lock() {
                                *b = None;
                            }
                            if let Ok(mut c) = cfg_c.lock() {
                                c.updater.last_checked_utc = Some(now_iso);
                                // M1: clear ETag when an update is available so restarts never
                                // receive a 304 Not Modified that hides the pending update.
                                c.updater.last_etag = None;
                                rev_c.fetch_add(1, Ordering::AcqRel);
                            }
                            save_c();
                            if let Ok(mut st) = status_c.lock() {
                                *st = UpdateStatus::Available(release);
                                busy_guard.release();
                            }
                        }
                        Err(err) => {
                            if !manual && let Ok(mut b) = backoff_c.lock() {
                                *b = Some(Instant::now() + Duration::from_secs(3600));
                            }
                            if let Ok(mut st) = status_c.lock() {
                                *st = if manual {
                                    UpdateStatus::Error(err)
                                } else if let Some(rel) = prev_available {
                                    UpdateStatus::Available(Box::new(rel))
                                } else {
                                    UpdateStatus::Idle
                                };
                                busy_guard.release();
                            }
                        }
                    }
                }) {
                Ok(handle) => {
                    *worker_slot = Some(handle);
                }
                Err(err) => {
                    if let Ok(mut st) = status.lock() {
                        *st = UpdateStatus::Error(format!("Failed to start update check: {err}"));
                    }
                }
            }
        })
    };

    let spawn_update_download = {
        let cfg = Arc::clone(&config);
        let status = Arc::clone(&update_status);
        let cancel = Arc::clone(&update_cancel);
        let busy = Arc::clone(&update_busy);
        let worker = Arc::clone(&updater_worker);
        let run = Arc::clone(&running);
        Arc::new(move || {
            let release = {
                let st = status.lock().unwrap_or_else(|e| e.into_inner());
                st.available_release().cloned()
            };
            let Some(release) = release else {
                return;
            };
            if busy
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return;
            }
            let mut busy_guard = BusyGuard(Arc::clone(&busy));
            cancel.store(false, Ordering::Relaxed);
            let include_pre = cfg
                .lock()
                .map(|g| g.updater.include_prereleases)
                .unwrap_or(false);
            let status_c = Arc::clone(&status);
            let cancel_c = Arc::clone(&cancel);
            let run_c = Arc::clone(&run);
            let mut worker_slot = worker.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev_handle) = worker_slot.take() {
                let _ = prev_handle.join();
            }

            // C1 security boundary: non-elevated Per-Machine installs NEVER stage an installer
            // under user-writable %LOCALAPPDATA% before UAC; elevate our own protected Program Files
            // binary (`--apply-per-machine-update`) instead!
            if install_mode == InstallMode::InstalledPerMachine && !is_elevated {
                if let Ok(mut st) = status.lock() {
                    *st = UpdateStatus::LaunchingInstaller {
                        version: release.version.clone(),
                    };
                }
                match std::thread::Builder::new()
                    .name("rusty-update-elevated".to_string())
                    .spawn(move || {
                        match updater::launch_elevated_per_machine_self_update(include_pre, &run_c)
                        {
                            Ok(Some(0)) | Ok(None) => {
                                run_c.store(false, Ordering::Relaxed);
                                busy_guard.release();
                            }
                            Ok(Some(code))
                                if code == updater::ELEVATED_UPDATE_UP_TO_DATE_EXIT_CODE as u32 =>
                            {
                                if let Ok(mut st) = status_c.lock() {
                                    *st = UpdateStatus::UpToDate;
                                    busy_guard.release();
                                }
                            }
                            Ok(Some(code)) => {
                                if let Ok(mut st) = status_c.lock() {
                                    *st = UpdateStatus::Error(format!(
                                        "Elevated updater failed (exit code {code})."
                                    ));
                                    busy_guard.release();
                                }
                            }
                            Err(err) => {
                                if let Ok(mut st) = status_c.lock() {
                                    *st = UpdateStatus::Error(err);
                                    busy_guard.release();
                                }
                            }
                        }
                    }) {
                    Ok(handle) => {
                        *worker_slot = Some(handle);
                    }
                    Err(err) => {
                        if let Ok(mut st) = status.lock() {
                            *st = UpdateStatus::Error(format!(
                                "Failed to start elevated updater: {err}"
                            ));
                        }
                    }
                }
                return;
            }

            if let Ok(mut st) = status.lock() {
                *st = UpdateStatus::Downloading {
                    version: release.version.clone(),
                    downloaded_bytes: 0,
                    total_bytes: release.asset_size,
                };
            }
            match std::thread::Builder::new()
                .name("rusty-update-download".to_string())
                .spawn(move || {
                    let ver_prog = release.version.clone();
                    let ver_vfy = release.version.clone();
                    let mut last_update: Option<Instant> = None;
                    let payload = updater::download_and_verify_update(
                        &release,
                        install_mode,
                        &cancel_c,
                        |downloaded, total| {
                            let now = Instant::now();
                            if downloaded == total
                                || last_update.is_none_or(|prev| {
                                    now.duration_since(prev) >= Duration::from_millis(120)
                                })
                            {
                                last_update = Some(now);
                                if let Ok(mut st) = status_c.lock() {
                                    *st = UpdateStatus::Downloading {
                                        version: ver_prog.clone(),
                                        downloaded_bytes: downloaded,
                                        total_bytes: total,
                                    };
                                }
                            }
                        },
                        || {
                            if let Ok(mut st) = status_c.lock() {
                                *st = UpdateStatus::Verifying {
                                    version: ver_vfy.clone(),
                                };
                            }
                        },
                    );
                    match payload {
                        Ok(payload) => {
                            if cancel_c.load(Ordering::Relaxed) {
                                let _ = std::fs::remove_dir_all(&payload.staging_dir);
                                if let Ok(mut st) = status_c.lock() {
                                    *st = UpdateStatus::Available(Box::new(release));
                                    busy_guard.release();
                                }
                                return;
                            }
                            if let Ok(mut st) = status_c.lock() {
                                *st = UpdateStatus::LaunchingInstaller {
                                    version: payload.version.clone(),
                                };
                            }
                            match updater::launch_verified_update(&payload, is_elevated) {
                                Ok(()) => {
                                    // Installer / portable updater is running and waiting for us to exit cleanly.
                                    run_c.store(false, Ordering::Relaxed);
                                    busy_guard.release();
                                }
                                Err(err) => {
                                    let _ = std::fs::remove_dir_all(&payload.staging_dir);
                                    if let Ok(mut st) = status_c.lock() {
                                        *st = UpdateStatus::Error(err);
                                        busy_guard.release();
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            if let Ok(mut st) = status_c.lock() {
                                if cancel_c.load(Ordering::Relaxed) {
                                    *st = UpdateStatus::Available(Box::new(release));
                                } else {
                                    *st = UpdateStatus::Error(err);
                                }
                                busy_guard.release();
                            }
                        }
                    }
                }) {
                Ok(handle) => {
                    *worker_slot = Some(handle);
                }
                Err(err) => {
                    if let Ok(mut st) = status.lock() {
                        *st =
                            UpdateStatus::Error(format!("Failed to start update download: {err}"));
                    }
                }
            }
        })
    };

    // 6. Loopback IPC Server for the short-lived `--editor` child process
    let ipc_server = {
        let cfg = Arc::clone(&config);
        let rev = Arc::clone(&config_rev);
        let periphs = Arc::clone(&peripherals);
        let mgr = Arc::clone(&peripheral_manager);
        let sched = Arc::clone(&scheduler);
        let lf = Arc::clone(&last_frame);
        let queue_save = Arc::clone(&request_config_save);
        let dirty = Arc::clone(&pill_dirty);
        let run = Arc::clone(&running);
        let focus_flag = Arc::clone(&editor_focus_requested);
        let save_error = Arc::clone(&config_save_error);
        let upd_status = Arc::clone(&update_status);
        let upd_cancel = Arc::clone(&update_cancel);
        let trigger_check = Arc::clone(&spawn_update_check);
        let trigger_download = Arc::clone(&spawn_update_download);
        IpcServerHandle::spawn(Arc::clone(&running), move |cmd| match cmd {
            IpcCommand::GetState => {
                let (c, cur_rev) = {
                    let g = cfg.lock().unwrap_or_else(|e| e.into_inner());
                    (g.clone(), rev.load(Ordering::Acquire))
                };
                let p = periphs.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let gs = sched.gamesense().status();
                let gs_state = match gs.state {
                    GameSenseConnectionState::Connected => "Connected",
                    GameSenseConnectionState::Connecting => "Connecting",
                    GameSenseConnectionState::Error => "Error",
                    GameSenseConnectionState::Disconnected => "Disconnected",
                }
                .to_string();
                let frame_opt = lf.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let (
                    oled_width,
                    oled_height,
                    oled_packed_bytes,
                    active_screen_name,
                    device_display_name,
                    seconds_remaining,
                    cpu_temp_c,
                    gpu_temp_c,
                    gpu_devices,
                    network_interfaces,
                    storage_drives,
                    all_sensors,
                    missing_metrics,
                    is_laptop,
                ) = if let Some(fr) = frame_opt {
                    let missing = MetricFormatter::missing_metrics(&fr.snapshot, &c);
                    (
                        fr.canvas.width,
                        fr.canvas.height,
                        fr.canvas.to_gamesense_bytes(),
                        fr.active_screen
                            .as_ref()
                            .map(|s| s.name.clone())
                            .unwrap_or_else(|| "--".to_string()),
                        fr.device_spec.display_name.to_string(),
                        fr.seconds_remaining,
                        fr.snapshot.cpu_temp_c,
                        fr.snapshot.gpu_temp_c,
                        fr.snapshot.gpu_devices,
                        fr.snapshot.network_interfaces,
                        fr.snapshot.storage_drives,
                        fr.snapshot.all_sensors,
                        missing,
                        fr.snapshot.is_laptop,
                    )
                } else {
                    (
                        128,
                        40,
                        vec![0u8; 640],
                        "--".to_string(),
                        "128x40".to_string(),
                        0.0,
                        None,
                        None,
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        false,
                    )
                };
                let cur_update_status =
                    upd_status.lock().unwrap_or_else(|e| e.into_inner()).clone();

                IpcResponse::State(Box::new(EditorSnapshot {
                    config: c,
                    config_rev: cur_rev,
                    config_save_error: save_error.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                    peripherals: p,
                    gamesense_state: gs_state,
                    gamesense_error: gs.last_error,
                    oled_width,
                    oled_height,
                    oled_packed_bytes,
                    active_screen_name,
                    device_display_name,
                    seconds_remaining,
                    is_paused: sched.is_paused(),
                    cpu_temp_c,
                    gpu_temp_c,
                    gpu_devices,
                    network_interfaces,
                    storage_drives,
                    all_sensors,
                    missing_metrics,
                    is_laptop,
                    is_admin: is_elevated,
                    pawnio_installed: TelemetryService::is_pawnio_installed(),
                    pawnio_bundled,
                    daemon_quitting: !run.load(Ordering::Relaxed),
                    focus_requested: focus_flag.swap(false, Ordering::Relaxed),
                    app_version: updater::APP_VERSION.to_string(),
                    install_mode,
                    update_status: cur_update_status,
                    release_signing_enforced,
                }))
            }
            IpcCommand::SaveConfig {
                config: incoming_box,
                reset_pill_position,
            } => {
                let mut incoming = *incoming_box;
                ConfigService::normalize(&mut incoming);
                Localizer::set_language_opt(incoming.language.as_deref());
                let new_rev = {
                    let mut guard = cfg.lock().unwrap_or_else(|e| e.into_inner());
                    if !reset_pill_position {
                        // Preserve live dragged pill coordinates so editor edits never race with drag.
                        incoming.pill_widget.pos_x = guard.pill_widget.pos_x;
                        incoming.pill_widget.pos_y = guard.pill_widget.pos_y;
                    } else {
                        incoming.pill_widget.pos_x = None;
                        incoming.pill_widget.pos_y = None;
                    }
                    // Preserve daemon-owned updater cache fields (clear ETag if prerelease channel changed).
                    if incoming.updater.include_prereleases != guard.updater.include_prereleases {
                        incoming.updater.last_etag = None;
                    } else {
                        incoming.updater.last_etag = guard.updater.last_etag.clone();
                    }
                    incoming.updater.last_checked_utc = guard.updater.last_checked_utc.clone();
                    incoming.updater.skipped_version = guard.updater.skipped_version.clone();

                    *guard = incoming.clone();
                    rev.fetch_add(1, Ordering::AcqRel) + 1
                };
                sched.update_config(incoming);
                queue_save();
                dirty.fetch_add(1, Ordering::Relaxed);
                IpcResponse::Saved {
                    config_rev: new_rev,
                }
            }
            IpcCommand::NextScreen => {
                sched.next_screen();
                IpcResponse::Ok
            }
            IpcCommand::PrevScreen => {
                sched.previous_screen();
                IpcResponse::Ok
            }
            IpcCommand::PinScreen(id) => {
                sched.pin_screen(id);
                IpcResponse::Ok
            }
            IpcCommand::TogglePause => {
                sched.toggle_pause();
                IpcResponse::Ok
            }
            IpcCommand::TriggerTestAlert => {
                sched.trigger_test_alert(ChronoDuration::seconds(5));
                IpcResponse::Ok
            }
            IpcCommand::ReloadPawnIoDriver => {
                sched.provider().reload_driver();
                IpcResponse::Ok
            }
            IpcCommand::GetDiagnosticReport => {
                IpcResponse::DiagnosticReport(mgr.generate_diagnostic_report())
            }
            IpcCommand::CheckForUpdates => {
                trigger_check(true);
                IpcResponse::Ok
            }
            IpcCommand::DownloadAndInstallUpdate => {
                trigger_download();
                IpcResponse::Ok
            }
            IpcCommand::CancelUpdateDownload => {
                upd_cancel.store(true, Ordering::Relaxed);
                IpcResponse::Ok
            }
            IpcCommand::SkipUpdateVersion(ver) => {
                {
                    let mut guard = cfg.lock().unwrap_or_else(|e| e.into_inner());
                    guard.updater.skipped_version = Some(ver.clone());
                    rev.fetch_add(1, Ordering::AcqRel);
                }
                queue_save();
                if let Ok(mut st) = upd_status.lock()
                    && st
                        .available_release()
                        .is_some_and(|r| r.version == ver || r.tag_name == ver)
                {
                    *st = UpdateStatus::Idle;
                }
                IpcResponse::Ok
            }
            IpcCommand::DismissUpdateError => {
                if let Ok(mut st) = upd_status.lock()
                    && matches!(*st, UpdateStatus::Error(_))
                {
                    *st = UpdateStatus::Idle;
                }
                IpcResponse::Ok
            }
            IpcCommand::RequestQuit => {
                run.store(false, Ordering::Relaxed);
                IpcResponse::Ok
            }
        })
        .ok()
    };

    // 7. System Tray Menu (native Win32 tray-icon + muda)
    let menu = Menu::new();
    let item_open = MenuItem::new(Localizer::format("Tray_Open", &["RustyEngine"]), true, None);
    let item_update = MenuItem::new(Localizer::get("Tray_CheckUpdates"), true, None);
    let item_pause = MenuItem::new(Localizer::get("Tray_Pause"), true, None);
    let item_next = MenuItem::new(Localizer::get("Tray_Next"), true, None);
    let item_prev = MenuItem::new(Localizer::get("Tray_Previous"), true, None);
    let item_pill = MenuItem::new(Localizer::get("Tray_TogglePill"), true, None);
    let item_pill_lock = MenuItem::new(Localizer::get("Tray_LockPill"), true, None);
    let item_pill_ct = MenuItem::new(Localizer::get("Tray_ClickThroughPill"), true, None);
    let item_exit = MenuItem::new(Localizer::get("Tray_Exit"), true, None);

    let _ = menu.append(&item_open);
    if UPDATES_ENABLED {
        let _ = menu.append(&item_update);
    }
    let _ = menu.append_items(&[
        &PredefinedMenuItem::separator(),
        &item_pause,
        &item_next,
        &item_prev,
        &PredefinedMenuItem::separator(),
        &item_pill,
        &item_pill_lock,
        &item_pill_ct,
        &PredefinedMenuItem::separator(),
        &item_exit,
    ]);

    let _tray_icon = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        // The left button opens the editor. With the menu on it too, its release waits in the queue
        // until the menu closes and then opens the editor after any click elsewhere.
        .with_menu_on_left_click(false)
        .with_tooltip("RustyEngine")
        .with_icon(create_fallback_tray_icon())
        .build()
        .ok();

    let mut editor_child: Option<Child> = None;
    let mut last_tray_paused = false;
    let mut last_tray_lang = Localizer::current_language();
    let mut last_tray_update_ver: Option<String> = None;
    let mut last_tray_peripherals = true;
    // Wait 30s after startup before evaluating the 24h background auto-update schedule.
    let mut next_auto_check = Instant::now() + Duration::from_secs(30);

    // Main lightweight non-blocking daemon loop:
    // Tray menus, SingleInstanceGuard events, and Pill callbacks are NEVER starved while the editor is open!
    while running.load(Ordering::Relaxed) {
        if guard.poll_exit_requested() {
            running.store(false, Ordering::Relaxed);
            break;
        }
        if guard.poll_show_requested() {
            open_editor_requested.store(true, Ordering::Relaxed);
        }

        // Periodic background auto-update schedule check (every 60s evaluates 24h interval + error backoff)
        let now_inst = Instant::now();
        if UPDATES_ENABLED && now_inst >= next_auto_check {
            next_auto_check = now_inst + Duration::from_secs(60);
            let backoff_active = auto_check_backoff_until
                .lock()
                .ok()
                .and_then(|g| *g)
                .is_some_and(|until| now_inst < until);
            let due = !backoff_active && {
                let g = config.lock().unwrap_or_else(|e| e.into_inner());
                should_auto_check(&g.updater, Utc::now())
            };
            if due && !update_busy.load(Ordering::Acquire) {
                spawn_update_check(false);
            }
        }

        // Reap exited editor child process and trim working set
        if let Some(child) = editor_child.as_mut()
            && matches!(child.try_wait(), Ok(Some(_)))
        {
            editor_child = None;
            scheduler.pin_screen(None);
            windows_sys::trim_working_set();
        }

        let is_paused = scheduler.is_paused();
        let cur_lang = Localizer::current_language();
        let cur_update_ver = update_status
            .lock()
            .ok()
            .and_then(|st| st.available_release().map(|r| r.version.clone()));
        if cur_lang != last_tray_lang {
            item_open.set_text(Localizer::format("Tray_Open", &["RustyEngine"]));
            item_update.set_text(match &cur_update_ver {
                Some(v) => Localizer::format("Tray_UpdateAvailable", &[v]),
                None => Localizer::get("Tray_CheckUpdates"),
            });
            item_pause.set_text(if is_paused {
                Localizer::get("Tray_Resume")
            } else {
                Localizer::get("Tray_Pause")
            });
            item_next.set_text(Localizer::get("Tray_Next"));
            item_prev.set_text(Localizer::get("Tray_Previous"));
            item_pill.set_text(Localizer::get("Tray_TogglePill"));
            item_pill_lock.set_text(Localizer::get("Tray_LockPill"));
            item_pill_ct.set_text(Localizer::get("Tray_ClickThroughPill"));
            item_exit.set_text(Localizer::get("Tray_Exit"));
            last_tray_lang = cur_lang;
            last_tray_paused = is_paused;
            last_tray_update_ver = cur_update_ver;
        } else {
            if is_paused != last_tray_paused {
                item_pause.set_text(if is_paused {
                    Localizer::get("Tray_Resume")
                } else {
                    Localizer::get("Tray_Pause")
                });
                last_tray_paused = is_paused;
            }
            if cur_update_ver != last_tray_update_ver {
                item_update.set_text(match &cur_update_ver {
                    Some(v) => Localizer::format("Tray_UpdateAvailable", &[v]),
                    None => Localizer::get("Tray_CheckUpdates"),
                });
                last_tray_update_ver = cur_update_ver;
            }
        }

        // The pill shows only wireless devices.
        let peripherals_on = config.lock().map_or(true, |c| c.peripherals.enabled);
        if peripherals_on != last_tray_peripherals {
            for item in [&item_pill, &item_pill_lock, &item_pill_ct] {
                item.set_enabled(peripherals_on);
            }
            last_tray_peripherals = peripherals_on;
        }

        while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = ev
            {
                open_editor_requested.store(true, Ordering::Relaxed);
            }
        }

        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            if ev.id == item_open.id() {
                open_editor_requested.store(true, Ordering::Relaxed);
            } else if ev.id == item_update.id() {
                open_editor_requested.store(true, Ordering::Relaxed);
                let has_avail = update_status
                    .lock()
                    .ok()
                    .is_some_and(|st| st.available_release().is_some());
                if !has_avail {
                    spawn_update_check(true);
                }
            } else if ev.id == item_pause.id() {
                scheduler.toggle_pause();
            } else if ev.id == item_next.id() {
                scheduler.next_screen();
            } else if ev.id == item_prev.id() {
                scheduler.previous_screen();
            } else if ev.id == item_pill.id() {
                if let Ok(mut c) = config.lock() {
                    c.pill_widget.enabled = !c.pill_widget.enabled;
                    let snap = c.clone();
                    config_rev.fetch_add(1, Ordering::AcqRel);
                    drop(c);
                    scheduler.update_config(snap);
                    request_config_save();
                    pill_dirty.fetch_add(1, Ordering::Relaxed);
                }
            } else if ev.id == item_pill_lock.id() {
                if let Ok(mut c) = config.lock() {
                    c.pill_widget.lock_position = !c.pill_widget.lock_position;
                    let snap = c.clone();
                    config_rev.fetch_add(1, Ordering::AcqRel);
                    drop(c);
                    scheduler.update_config(snap);
                    request_config_save();
                    pill_dirty.fetch_add(1, Ordering::Relaxed);
                }
            } else if ev.id == item_pill_ct.id() {
                if let Ok(mut c) = config.lock() {
                    c.pill_widget.click_through = !c.pill_widget.click_through;
                    let snap = c.clone();
                    config_rev.fetch_add(1, Ordering::AcqRel);
                    drop(c);
                    scheduler.update_config(snap);
                    request_config_save();
                    pill_dirty.fetch_add(1, Ordering::Relaxed);
                }
            } else if ev.id == item_exit.id() {
                running.store(false, Ordering::Relaxed);
                break;
            }
        }

        if open_editor_requested.swap(false, Ordering::Relaxed) {
            if editor_child.is_some() {
                editor_focus_requested.store(true, Ordering::Relaxed);
            } else if let Some(server) = &ipc_server
                && let Ok(exe) = std::env::current_exe()
                && let Ok(child) = Command::new(exe)
                    .args(["--editor", "--ipc-port", &server.port.to_string()])
                    .env("RUSTY_ENGINE_IPC_TOKEN", &server.token)
                    .spawn()
            {
                editor_child = Some(child);
            }
        }

        // Pump Windows tray messages on the main thread
        #[cfg(windows)]
        {
            use windows::Win32::UI::WindowsAndMessaging::{
                DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
            };
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }

        std::thread::sleep(Duration::from_millis(50));
    }

    update_cancel.store(true, Ordering::Relaxed);
    if let Some(mut child) = editor_child {
        let _ = child.kill();
        let _ = child.wait();
    }
    if let Some(server) = ipc_server {
        server.join();
    }
    if let Some(handle) = updater_worker
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        let _ = handle.join();
    }
    let _ = periph_handle.join();
    let _ = sched_handle.join();
    let _ = pill_handle.join();
    // Close the config saver channel and flush any pending write before exiting.
    save_tx.lock().unwrap_or_else(|e| e.into_inner()).take();
    let _ = saver_handle.join();
    drop(guard);
}
