#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod gui;
mod ipc;
mod pill_renderer;
mod pill_window;
mod windows_sys;

use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{Duration as ChronoDuration, Utc};
use muda::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use rusty_engine_core::config::ConfigService;
use rusty_engine_core::gamesense::{GameSenseClient, GameSenseClientApi, GameSenseConnectionState};
use rusty_engine_core::localization::Localizer;
use rusty_engine_core::peripherals::PeripheralState;
use rusty_engine_core::scheduler::{RenderedFrame, ScreenSchedulerService};
use rusty_engine_peripherals::PeripheralManager;
use rusty_engine_telemetry::TelemetryService;
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

use crate::ipc::{EditorSnapshot, IpcCommand, IpcResponse, IpcServerHandle};
use crate::pill_window::{PillCommand, spawn_pill_thread};
use crate::windows_sys::SingleInstanceGuard;

fn create_fallback_tray_icon() -> Icon {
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
    Icon::from_rgba(rgba, size as u32, size as u32).expect("valid fallback tray icon")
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
    let is_elevated = windows_sys::is_running_as_administrator();

    let Some(guard) = SingleInstanceGuard::try_acquire(is_elevated, !start_minimized_arg) else {
        return;
    };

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
                let mut first = true;
                while run.load(Ordering::Relaxed) {
                    let p_cfg = cfg
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .peripherals
                        .clone();
                    let list = mgr.poll_once(&p_cfg, first);
                    first = false;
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
    let save_tx: Arc<Mutex<Option<std::sync::mpsc::Sender<()>>>> =
        Arc::new(Mutex::new(Some(save_tx_raw)));
    let saver_handle = {
        let cfg = Arc::clone(&config);
        let cfg_svc = Arc::clone(&config_service);
        std::thread::Builder::new()
            .name("rusty-config-saver".to_string())
            .spawn(move || {
                while save_rx.recv().is_ok() {
                    while save_rx.recv_timeout(Duration::from_millis(250)).is_ok() {}
                    let latest = cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let _ = cfg_svc.save(&latest);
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
                    drop(c);
                    rev.fetch_add(1, Ordering::AcqRel);
                    sched.update_config(snap);
                    queue_save();
                    dirty.fetch_add(1, Ordering::Relaxed);
                }
            }
            PillCommand::ToggleClickThrough => {
                if let Ok(mut c) = cfg.lock() {
                    c.pill_widget.click_through = !c.pill_widget.click_through;
                    let snap = c.clone();
                    drop(c);
                    rev.fetch_add(1, Ordering::AcqRel);
                    sched.update_config(snap);
                    queue_save();
                    dirty.fetch_add(1, Ordering::Relaxed);
                }
            }
            PillCommand::HidePill => {
                if let Ok(mut c) = cfg.lock() {
                    c.pill_widget.enabled = false;
                    let snap = c.clone();
                    drop(c);
                    rev.fetch_add(1, Ordering::AcqRel);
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
                    drop(c);
                    rev.fetch_add(1, Ordering::AcqRel);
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

    // 5. Loopback IPC Server for the short-lived `--editor` child process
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
                    all_sensors,
                ) = if let Some(fr) = frame_opt {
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
                        fr.snapshot.all_sensors,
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
                    )
                };

                IpcResponse::State(Box::new(EditorSnapshot {
                    config: c,
                    config_rev: cur_rev,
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
                    all_sensors,
                    is_admin: is_elevated,
                    pawnio_installed: TelemetryService::is_pawnio_installed(),
                    pawnio_bundled,
                    daemon_quitting: !run.load(Ordering::Relaxed),
                    focus_requested: focus_flag.swap(false, Ordering::Relaxed),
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
            IpcCommand::SelectScreen(id) => {
                sched.select_screen_by_id(&id);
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
            IpcCommand::RequestQuit => {
                run.store(false, Ordering::Relaxed);
                IpcResponse::Ok
            }
        })
        .ok()
    };

    // 6. System Tray Menu (native Win32 tray-icon + muda)
    let menu = Menu::new();
    let item_open = MenuItem::new(Localizer::format("Tray_Open", &["RustyEngine"]), true, None);
    let item_pause = MenuItem::new(Localizer::get("Tray_Pause"), true, None);
    let item_next = MenuItem::new(Localizer::get("Tray_Next"), true, None);
    let item_prev = MenuItem::new(Localizer::get("Tray_Previous"), true, None);
    let item_pill = MenuItem::new(Localizer::get("Tray_TogglePill"), true, None);
    let item_pill_lock = MenuItem::new(Localizer::get("Tray_LockPill"), true, None);
    let item_pill_ct = MenuItem::new(Localizer::get("Tray_ClickThroughPill"), true, None);
    let item_exit = MenuItem::new(Localizer::get("Tray_Exit"), true, None);

    let _ = menu.append_items(&[
        &item_open,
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
        .with_tooltip("RustyEngine")
        .with_icon(create_fallback_tray_icon())
        .build()
        .ok();

    let mut editor_child: Option<Child> = None;
    let mut last_tray_paused = false;
    let mut last_tray_lang = Localizer::current_language();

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

        // Reap exited editor child process and trim working set
        if let Some(child) = editor_child.as_mut()
            && matches!(child.try_wait(), Ok(Some(_)))
        {
            editor_child = None;
            windows_sys::trim_working_set();
        }

        let is_paused = scheduler.is_paused();
        let cur_lang = Localizer::current_language();
        if cur_lang != last_tray_lang {
            item_open.set_text(Localizer::format("Tray_Open", &["RustyEngine"]));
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
        } else if is_paused != last_tray_paused {
            item_pause.set_text(if is_paused {
                Localizer::get("Tray_Resume")
            } else {
                Localizer::get("Tray_Pause")
            });
            last_tray_paused = is_paused;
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
                    drop(c);
                    config_rev.fetch_add(1, Ordering::AcqRel);
                    scheduler.update_config(snap);
                    request_config_save();
                    pill_dirty.fetch_add(1, Ordering::Relaxed);
                }
            } else if ev.id == item_pill_lock.id() {
                if let Ok(mut c) = config.lock() {
                    c.pill_widget.lock_position = !c.pill_widget.lock_position;
                    let snap = c.clone();
                    drop(c);
                    config_rev.fetch_add(1, Ordering::AcqRel);
                    scheduler.update_config(snap);
                    request_config_save();
                    pill_dirty.fetch_add(1, Ordering::Relaxed);
                }
            } else if ev.id == item_pill_ct.id() {
                if let Ok(mut c) = config.lock() {
                    c.pill_widget.click_through = !c.pill_widget.click_through;
                    let snap = c.clone();
                    drop(c);
                    config_rev.fetch_add(1, Ordering::AcqRel);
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

    if let Some(mut child) = editor_child {
        let _ = child.kill();
        let _ = child.wait();
    }
    if let Some(server) = ipc_server {
        server.join();
    }
    let _ = periph_handle.join();
    let _ = sched_handle.join();
    let _ = pill_handle.join();
    // Close the config saver channel and flush any pending write before exiting.
    save_tx.lock().unwrap_or_else(|e| e.into_inner()).take();
    let _ = saver_handle.join();
    drop(guard);
}
