#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod gui;
mod pill_renderer;
mod pill_window;
mod windows_sys;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use muda::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use rusty_engine_core::config::ConfigService;
use rusty_engine_core::gamesense::{GameSenseClient, GameSenseClientApi};
use rusty_engine_core::localization::Localizer;
use rusty_engine_core::peripherals::PeripheralState;
use rusty_engine_core::scheduler::{RenderedFrame, ScreenSchedulerService};
use rusty_engine_peripherals::PeripheralManager;
use rusty_engine_telemetry::TelemetryService;
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

use crate::gui::{SharedAppState, run_editor_window};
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

    let start_minimized_arg = args.iter().any(|a| a.eq_ignore_ascii_case("--minimized"));
    let is_elevated = windows_sys::is_running_as_administrator();

    let Some(guard) = SingleInstanceGuard::try_acquire(is_elevated, !start_minimized_arg) else {
        return;
    };

    let config_service = ConfigService::new(None);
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
    let running = Arc::new(AtomicBool::new(true));
    let open_editor_requested = Arc::new(AtomicBool::new(!start_minimized));

    // 1. Background Peripheral Worker Thread (HID 2.4 GHz + Bluetooth + Controllers + Sleep Cache)
    let periph_handle = {
        let cfg = Arc::clone(&config);
        let mgr = Arc::clone(&peripheral_manager);
        let store = Arc::clone(&peripherals);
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

    // 3. Background Native Win32 Floating Pill Widget Thread
    let pill_callback: pill_window::PillCallback = {
        let cfg = Arc::clone(&config);
        let open_flag = Arc::clone(&open_editor_requested);
        let cfg_svc = ConfigService::new(None);
        Arc::new(move |cmd| match cmd {
            PillCommand::OpenEditor => open_flag.store(true, Ordering::Relaxed),
            PillCommand::ToggleLock => {
                if let Ok(mut c) = cfg.lock() {
                    c.pill_widget.lock_position = !c.pill_widget.lock_position;
                    let _ = cfg_svc.save(&c);
                }
            }
            PillCommand::ToggleClickThrough => {
                if let Ok(mut c) = cfg.lock() {
                    c.pill_widget.click_through = !c.pill_widget.click_through;
                    let _ = cfg_svc.save(&c);
                }
            }
            PillCommand::HidePill => {
                if let Ok(mut c) = cfg.lock() {
                    c.pill_widget.enabled = false;
                    let _ = cfg_svc.save(&c);
                }
            }
            PillCommand::PositionChanged(x, y) => {
                if let Ok(mut c) = cfg.lock() {
                    c.pill_widget.pos_x = Some(x);
                    c.pill_widget.pos_y = Some(y);
                    let _ = cfg_svc.save(&c);
                }
            }
        })
    };
    let pill_handle = spawn_pill_thread(
        Arc::clone(&config),
        Arc::clone(&peripherals),
        Arc::clone(&running),
        pill_callback,
    );

    // 4. System Tray Menu (native Win32 tray-icon + muda)
    let menu = Menu::new();
    let item_open = MenuItem::new("Open RustyEngine", true, None);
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

    let shared_state = Arc::new(SharedAppState {
        config_service,
        config: Arc::clone(&config),
        peripherals: Arc::clone(&peripherals),
        peripheral_manager: Arc::clone(&peripheral_manager),
        scheduler: Arc::clone(&scheduler),
        last_frame: Arc::clone(&last_frame),
        quit_requested: Arc::new(AtomicBool::new(false)),
    });

    // Main lightweight daemon loop: wakes up on-demand egui editor when requested, frees GUI RAM on close!
    while running.load(Ordering::Relaxed) {
        if guard.poll_exit_requested() || shared_state.quit_requested.load(Ordering::Relaxed) {
            running.store(false, Ordering::Relaxed);
            break;
        }
        if guard.poll_show_requested() {
            open_editor_requested.store(true, Ordering::Relaxed);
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
                    let _ = shared_state.config_service.save(&c);
                }
            } else if ev.id == item_pill_lock.id() {
                if let Ok(mut c) = config.lock() {
                    c.pill_widget.lock_position = !c.pill_widget.lock_position;
                    let _ = shared_state.config_service.save(&c);
                }
            } else if ev.id == item_pill_ct.id() {
                if let Ok(mut c) = config.lock() {
                    c.pill_widget.click_through = !c.pill_widget.click_through;
                    let _ = shared_state.config_service.save(&c);
                }
            } else if ev.id == item_exit.id() {
                running.store(false, Ordering::Relaxed);
                break;
            }
        }

        if open_editor_requested.swap(false, Ordering::Relaxed) {
            run_editor_window(Arc::clone(&shared_state));
            let minimize_on_close = config
                .lock()
                .map(|c| c.minimize_to_tray_on_close)
                .unwrap_or(true);
            if !minimize_on_close || shared_state.quit_requested.load(Ordering::Relaxed) {
                running.store(false, Ordering::Relaxed);
                break;
            }
        }

        // Pump Windows tray messages on the main thread when editor window is closed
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

    let _ = periph_handle.join();
    let _ = sched_handle.join();
    let _ = pill_handle.join();
    drop(guard);
}
