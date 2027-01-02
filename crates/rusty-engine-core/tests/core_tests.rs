use std::sync::{Arc, Mutex};

use chrono::{Duration, Utc};
use rusty_engine_core::config::{ConfigPresets, ConfigService};
use rusty_engine_core::gamesense::{GameSenseClientApi, GameSenseConnectionState, GameSenseStatus};
use rusty_engine_core::hardware::{MetricFormatter, MetricHistoryStore, NetworkAdapterNames};
use rusty_engine_core::localization::{AppLanguage, Localizer, ScreenNames};
use rusty_engine_core::models::{
    AlertKind, AlertStatus, AppConfig, HardwareSnapshot, LayoutTemplate, MetricType,
    OledDeviceProfile, OledDeviceSpec, OledRenderMode, PillTheme, ScreenConfig, TemperatureUnit,
    WidgetSlotConfig,
};
use rusty_engine_core::peripherals::{
    BatteryState, ConnectionKind, DeviceStatus, MouseDpiState, PeripheralCapabilities,
    PeripheralKind, PeripheralState,
};
use rusty_engine_core::rendering::{OledRenderer, PixelCanvas};
use rusty_engine_core::scheduler::{ScreenSchedulerService, SnapshotProvider};

#[test]
fn locales_have_the_same_keys_and_placeholders() {
    let placeholders = |text: &str| -> Vec<String> {
        let mut found: Vec<String> = (0..10)
            .map(|i| format!("{{{i}}}"))
            .filter(|p| text.contains(p.as_str()))
            .collect();
        found.sort();
        found
    };
    let en = Localizer::map_for(AppLanguage::En);
    assert!(en.len() >= 230);
    for lang in AppLanguage::ALL {
        let map = Localizer::map_for(lang);
        assert_eq!(en.len(), map.len(), "{lang:?} has extra or missing keys");
        for (key, text) in en {
            let translated = map
                .get(key)
                .unwrap_or_else(|| panic!("Missing {lang:?} key: {key}"));
            assert_eq!(
                placeholders(text),
                placeholders(translated),
                "{lang:?} {key}"
            );
        }
    }
    assert_eq!(AppLanguage::parse_opt(Some("de-AT")), Some(AppLanguage::De));
    assert_eq!(AppLanguage::parse_opt(Some("cs-CZ")), Some(AppLanguage::Cs));
}

#[test]
fn network_adapter_filter_removes_hidden_and_qos_filters() {
    let input = vec![
        "Ethernet".to_string(),
        "Ethernet-QoS Packet Scheduler-0000".to_string(),
        "Ethernet-WFP Native MAC Layer LightWeight Filter-0000".to_string(),
        "Local Area Connection* 10".to_string(),
        "Wi-Fi".to_string(),
    ];
    let visible = NetworkAdapterNames::select_visible(&input);
    assert_eq!(visible, vec!["Ethernet".to_string(), "Wi-Fi".to_string()]);
}

#[test]
fn pixel_canvas_packs_msb_first_for_gamesense() {
    let mut canvas = PixelCanvas::new(128, 40);
    canvas.set_pixel(0, 0, true);
    canvas.set_pixel(7, 0, true);
    canvas.set_pixel(8, 0, true);
    let bytes = canvas.to_gamesense_bytes();
    assert_eq!(bytes.len(), 640);
    assert_eq!(bytes[0], 0b1000_0001);
    assert_eq!(bytes[1], 0b1000_0000);
}

#[test]
fn config_migrates_v2_csharp_json_to_v3_rusty_engine() {
    let legacy_json = r#"{
        "configVersion": 2,
        "language": "pl",
        "deviceProfile": "ApexPro_128x40",
        "renderMode": "Bitmap",
        "refreshIntervalMs": 1000,
        "screens": [
            {
                "id": "abc",
                "name": "CPU + GPU",
                "nameKey": "CpuGpu",
                "enabled": true,
                "durationSeconds": 5,
                "layout": "TwoLines",
                "slots": [
                    { "primaryMetric": "CpuLoad", "secondaryMetric": "CpuTemp" }
                ]
            }
        ]
    }"#;

    let mut cfg: AppConfig = serde_json::from_str(legacy_json).expect("v2 json parses");
    ConfigService::migrate(&mut cfg);
    ConfigService::normalize(&mut cfg);

    assert_eq!(cfg.config_version, AppConfig::CURRENT_VERSION);
    assert_eq!(cfg.language.as_deref(), Some("pl"));
    assert_eq!(cfg.screens[0].slots.len(), 2); // padded to TwoLines required count
    assert!(!cfg.pill_widget.enabled);
    assert!(cfg.peripherals.enable_bluetooth);
}

#[test]
fn pill_is_off_by_default_but_saved_choice_is_kept() {
    let fresh = AppConfig::default();
    assert!(!fresh.pill_widget.enabled);
    assert_eq!(fresh.pill_widget.theme, PillTheme::AutoWindows);

    let saved: AppConfig = serde_json::from_str(
        r#"{ "configVersion": 3, "pillWidget": { "enabled": true, "theme": "DarkSteel" } }"#,
    )
    .expect("v3 json parses");
    assert!(saved.pill_widget.enabled);
    assert_eq!(saved.pill_widget.theme, PillTheme::DarkSteel);
}

#[test]
fn peripheral_metrics_format_battery_dpi_and_charging() {
    let snap = HardwareSnapshot {
        peripherals: vec![
            PeripheralState {
                id: "incott:g23v2:522c".to_string(),
                default_name: "Incott G23 V2 Pro".to_string(),
                driver_id: "incott".to_string(),
                kind: PeripheralKind::Mouse,
                connection: ConnectionKind::Dongle24Ghz,
                status: DeviceStatus::Asleep,
                capabilities: PeripheralCapabilities::BATTERY
                    | PeripheralCapabilities::CHARGING
                    | PeripheralCapabilities::DPI,
                battery: Some(BatteryState {
                    percent: Some(74),
                    raw_percent: Some(74),
                    is_charging: false,
                    is_full: false,
                    is_cached: true,
                    parts: Vec::new(),
                }),
                dpi: Some(MouseDpiState {
                    dpi_x: 1600,
                    dpi_y: None,
                    stage: Some(2),
                    polling_rate_hz: Some(8000),
                    changed_at_ms: 0,
                }),
                updated_at: Utc::now(),
            },
            PeripheralState {
                id: "steelseries:nova5:2232".to_string(),
                default_name: "Arctis Nova 5".to_string(),
                driver_id: "steelseries".to_string(),
                kind: PeripheralKind::Headset,
                connection: ConnectionKind::Dongle24Ghz,
                status: DeviceStatus::Charging,
                capabilities: PeripheralCapabilities::BATTERY | PeripheralCapabilities::CHARGING,
                battery: Some(BatteryState::live(86, true)),
                dpi: None,
                updated_at: Utc::now(),
            },
        ],
        ..Default::default()
    };

    let cfg = ConfigPresets::create_default();
    let mouse_bat = MetricFormatter::resolve(&snap, MetricType::MouseBattery, &cfg, None, 0, false);
    let mouse_dpi = MetricFormatter::resolve(&snap, MetricType::MouseDpi, &cfg, None, 0, false);
    let headset_bat =
        MetricFormatter::resolve(&snap, MetricType::HeadsetBattery, &cfg, None, 0, false);

    assert_eq!(mouse_bat.text, "74%");
    assert_eq!(mouse_dpi.text, "1600DPI");
    assert_eq!(headset_bat.text, "86%+");
}

#[test]
fn blackwell_hotspot_lock_255c_is_filtered_out() {
    let snap = HardwareSnapshot {
        gpu_temp_c: Some(62.0),
        gpu_hot_spot_temp_c: Some(255.0),
        ..Default::default()
    };
    let cfg = ConfigPresets::create_default();

    let core = MetricFormatter::resolve(&snap, MetricType::GpuTemp, &cfg, None, 0, false);
    let hotspot = MetricFormatter::resolve(&snap, MetricType::GpuHotSpotTemp, &cfg, None, 0, false);

    assert_eq!(core.text, "62°C");
    assert_eq!(hotspot.text, "--");
}

#[test]
fn oled_renderer_draws_all_six_layouts_and_alert_screen() {
    let renderer = OledRenderer;
    let history = MetricHistoryStore::new(64);
    for v in [10.0, 25.0, 40.0, 65.0, 50.0, 80.0] {
        history.add_sample("CpuLoad", v);
    }

    let snap = HardwareSnapshot {
        cpu_load_percent: Some(42.0),
        cpu_temp_c: Some(61.0),
        gpu_load_percent: Some(77.0),
        gpu_temp_c: Some(68.0),
        ram_percent: Some(54.0),
        ram_used_gb: Some(17.2),
        ram_available_gb: Some(14.8),
        ..Default::default()
    };

    let cfg = ConfigPresets::create_default();
    let spec = OledDeviceSpec::from_profile(OledDeviceProfile::ApexPro_128x40);
    let no_alert = AlertStatus::default();

    for layout in [
        LayoutTemplate::TwoLines,
        LayoutTemplate::ThreeLines,
        LayoutTemplate::Grid2x2,
        LayoutTemplate::ProgressBars,
        LayoutTemplate::Sparkline,
        LayoutTemplate::HeroSingle,
    ] {
        let screen = ScreenConfig {
            id: "test".to_string(),
            name: "Test".to_string(),
            name_key: None,
            enabled: true,
            duration_seconds: 5,
            layout,
            show_icons: true,
            show_dividers: true,
            invert_colors: false,
            slots: vec![
                WidgetSlotConfig {
                    primary_metric: MetricType::CpuLoad,
                    secondary_metric: MetricType::CpuTemp,
                    show_progress_bar: true,
                    ..Default::default()
                },
                WidgetSlotConfig {
                    primary_metric: MetricType::GpuLoad,
                    secondary_metric: MetricType::GpuTemp,
                    show_progress_bar: true,
                    ..Default::default()
                },
                WidgetSlotConfig {
                    primary_metric: MetricType::RamPercent,
                    show_progress_bar: true,
                    ..Default::default()
                },
                WidgetSlotConfig {
                    primary_metric: MetricType::GpuTemp,
                    ..Default::default()
                },
            ],
        };
        let canvas =
            renderer.render_screen(&screen, &snap, &history, &cfg, spec, &no_alert, false, 0, 0);
        let bytes = canvas.to_gamesense_bytes();
        assert_eq!(bytes.len(), 640);
        assert!(
            bytes.iter().any(|&b| b != 0),
            "Layout {layout:?} rendered blank"
        );
    }

    let hot_alert = AlertStatus {
        is_active: true,
        title: "CPU HOT!".to_string(),
        detail: "CPU 92C (>85C)".to_string(),
        current_temp_c: 92.0,
        threshold_c: 85.0,
        kind: AlertKind::Cpu,
    };
    assert_eq!(
        OledRenderer::format_alert_detail(&hot_alert, TemperatureUnit::Celsius),
        "CPU 92°C (>85°C)"
    );
    assert_eq!(
        OledRenderer::format_alert_detail(&hot_alert, TemperatureUnit::Fahrenheit),
        "CPU 198°F (>185°F)"
    );
}

struct MockProvider(Mutex<HardwareSnapshot>);
impl SnapshotProvider for MockProvider {
    fn capture_snapshot(&self, _config: &AppConfig) -> HardwareSnapshot {
        self.0.lock().unwrap().clone()
    }
}

struct MockGameSense {
    bitmap_frames: Arc<Mutex<Vec<Vec<u8>>>>,
}
impl GameSenseClientApi for MockGameSense {
    fn status(&self) -> GameSenseStatus {
        GameSenseStatus {
            state: GameSenseConnectionState::Connected,
            endpoint_url: Some("http://127.0.0.1:12345".to_string()),
            last_error: None,
        }
    }
    fn ensure_connected(&self, _: OledDeviceSpec, _: OledRenderMode) -> bool {
        true
    }
    fn send_bitmap_frame(&self, _: OledDeviceSpec, packed_bytes: &[u8]) -> bool {
        self.bitmap_frames
            .lock()
            .unwrap()
            .push(packed_bytes.to_vec());
        true
    }
    fn send_text_frame(&self, _: OledDeviceSpec, _: &str, _: &str) -> bool {
        true
    }
    fn send_heartbeat(&self) {}
    fn stop_game(&self) {}
}

#[test]
fn scheduler_rotates_screens_and_respects_pause() {
    let snap = HardwareSnapshot {
        cpu_load_percent: Some(30.0),
        ..Default::default()
    };
    let frames = Arc::new(Mutex::new(Vec::new()));
    let cfg = ConfigPresets::create_default();
    let scheduler = ScreenSchedulerService::new(
        MockProvider(Mutex::new(snap)),
        MockGameSense {
            bitmap_frames: Arc::clone(&frames),
        },
        cfg,
    );

    let t0 = Utc::now();
    let f1 = scheduler.step_once(t0);
    assert_eq!(f1.active_screen_index, 0);
    assert!(f1.sent_to_device);

    // Advance past 5s duration -> rotates to screen 1 (Peripherals)
    let f2 = scheduler.step_once(t0 + Duration::seconds(6));
    assert_eq!(f2.active_screen_index, 1);
    assert_eq!(
        f2.active_screen
            .as_ref()
            .and_then(|s| s.name_key.as_deref()),
        Some(ScreenNames::PERIPHERALS)
    );

    // Pause keeps same screen even after long elapsed time
    scheduler.set_paused(true);
    let f3 = scheduler.step_once(t0 + Duration::seconds(60));
    assert_eq!(f3.active_screen_index, 1);
    assert!(f3.is_paused);
    assert_eq!(frames.lock().unwrap().len(), 3);
}

#[test]
fn pinned_screen_stays_until_released_and_rotation_goes_on_from_it() {
    let cfg = ConfigPresets::create_default();
    let pinned = cfg.screens[1].id.clone();
    let scheduler = ScreenSchedulerService::new(
        MockProvider(Mutex::new(HardwareSnapshot::default())),
        MockGameSense {
            bitmap_frames: Arc::default(),
        },
        cfg,
    );
    let t0 = Utc::now();
    scheduler.pin_screen(Some(pinned.clone()));
    for secs in [0, 30, 60] {
        let frame = scheduler.step_once(t0 + Duration::seconds(secs));
        assert_eq!(frame.active_screen.unwrap().id, pinned);
    }
    scheduler.pin_screen(None);
    let frame = scheduler.step_once(Utc::now());
    assert_eq!(frame.active_screen.unwrap().id, pinned);
}

#[test]
fn screens_of_wireless_devices_are_skipped_while_those_are_off() {
    let mut cfg = ConfigPresets::create_default();
    let count = cfg.screens.len();
    let wireless = ConfigPresets::create_peripherals_screen();
    assert!(wireless.is_peripherals_only());
    assert!(!cfg.screens[0].is_peripherals_only());
    cfg.peripherals.enabled = false;
    let scheduler = ScreenSchedulerService::new(
        MockProvider(Mutex::new(HardwareSnapshot::default())),
        MockGameSense {
            bitmap_frames: Arc::default(),
        },
        cfg,
    );
    let t0 = Utc::now();
    for i in 0..count as i64 * 2 {
        let frame = scheduler.step_once(t0 + Duration::seconds(i * 30));
        assert_eq!(frame.enabled_screen_count, count - 1);
        assert!(!frame.active_screen.unwrap().is_peripherals_only());
    }
}

#[test]
fn wireless_metrics_give_their_place_to_the_others_while_those_are_off() {
    let mut screen = ConfigPresets::create_default().screens[0].clone();
    screen.layout = LayoutTemplate::TwoLines;
    screen.slots.truncate(2);
    let (ram, dpi) = (MetricType::RamPercent, MetricType::MouseDpi);
    let none = MetricType::None;
    let mut shown = |first: [MetricType; 2], second: [MetricType; 2]| {
        for (slot, [primary, secondary]) in screen.slots.iter_mut().zip([first, second]) {
            slot.primary_metric = primary;
            slot.secondary_metric = secondary;
        }
        let slots = screen.clone().without_peripherals().slots;
        slots
            .iter()
            .filter(|s| s.is_active())
            .map(|s| [s.primary_metric, s.secondary_metric])
            .collect::<Vec<_>>()
    };
    assert_eq!(shown([ram, none], [dpi, dpi]), [[ram, none]]);
    assert_eq!(shown([ram, dpi], [dpi, ram]), [[ram, none], [ram, none]]);
    // Nothing would be left, so the screen is skipped as a whole.
    assert_eq!(shown([dpi, none], [dpi, dpi]), [[dpi, none], [dpi, dpi]]);

    // The bars do not draw the second metric, so it does not keep the screen.
    screen.layout = LayoutTemplate::ProgressBars;
    for slot in &mut screen.slots {
        slot.primary_metric = MetricType::MouseBattery;
        slot.secondary_metric = ram;
    }
    assert!(screen.is_peripherals_only());
}

#[test]
fn former_name_of_the_wireless_screen_still_follows_the_language() {
    let mut cfg = ConfigPresets::create_default();
    let screen = cfg
        .screens
        .iter_mut()
        .find(|s| s.is_peripherals_only())
        .unwrap();
    screen.name = "Батарея периферії".to_string();
    ConfigService::normalize(&mut cfg);
    let screen = cfg.screens.iter().find(|s| s.is_peripherals_only());
    let screen = screen.unwrap();
    assert!(screen.name_key.is_some());
    assert_eq!(screen.name, Localizer::get("ScreenName_Peripherals"));
}

#[test]
fn history_gets_one_sample_per_tick_and_restarts_on_unit_change() {
    let snap = HardwareSnapshot {
        cpu_load_percent: Some(30.0),
        cpu_temp_c: Some(50.0),
        ..Default::default()
    };
    // The default screens show the CPU load in more than one slot.
    let mut cfg = ConfigPresets::create_default();
    let cpu_slots = cfg
        .screens
        .iter()
        .flat_map(|s| &s.slots)
        .filter(|s| s.primary_metric == MetricType::CpuLoad)
        .count();
    assert!(cpu_slots > 1);
    let scheduler = ScreenSchedulerService::new(
        MockProvider(Mutex::new(snap)),
        MockGameSense {
            bitmap_frames: Arc::default(),
        },
        cfg.clone(),
    );
    let t0 = Utc::now();
    for i in 0..3 {
        scheduler.step_once(t0 + Duration::seconds(i));
    }
    let load = scheduler.history_samples(MetricType::CpuLoad, None);
    assert_eq!(load, vec![30.0, 30.0, 30.0]);

    cfg.temperature_unit = TemperatureUnit::Fahrenheit;
    scheduler.update_config(cfg);
    scheduler.step_once(t0 + Duration::seconds(3));
    let temp = scheduler.history_samples(MetricType::CpuTemp, None);
    assert_eq!(temp, vec![122.0]);
}

#[test]
fn gamesense_client_honors_reconnect_backoff() {
    use rusty_engine_core::gamesense::GameSenseClient;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_clone = Arc::clone(&calls);
    let client = GameSenseClient::with_resolver(Box::new(move || {
        calls_clone.fetch_add(1, Ordering::SeqCst);
        None
    }));

    let spec = OledDeviceSpec::from_profile(OledDeviceProfile::ApexPro_128x40);
    assert!(!client.ensure_connected(spec, OledRenderMode::Bitmap));
    assert!(!client.ensure_connected(spec, OledRenderMode::Bitmap));
    assert!(!client.ensure_connected(spec, OledRenderMode::Bitmap));
    // Resolver should only be invoked once while within the 3s reconnect backoff window.
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn config_handles_explicit_json_nulls_and_backs_up_corrupt_files() {
    let dir = std::env::temp_dir().join(format!(
        "rusty_engine_cfg_test_{}",
        uuid::Uuid::new_v4().simple()
    ));
    let cfg_path = dir.join("config.json");
    std::fs::create_dir_all(&dir).unwrap();

    // 1. Explicit nulls from legacy C# JSON should deserialize cleanly to defaults
    std::fs::write(
        &cfg_path,
        r#"{ "configVersion": 2, "screens": null, "temperatureAlert": null, "batteryAlert": null }"#,
    )
    .unwrap();
    let svc = ConfigService::new(Some(cfg_path.clone()));
    let loaded = svc.load();
    assert_eq!(loaded.config_version, 3);
    assert!(!loaded.screens.is_empty());

    // 2. Corrupt JSON must be preserved as .corrupt.bak before returning defaults
    std::fs::write(&cfg_path, "{ not valid json").unwrap();
    let recovered = svc.load();
    assert!(!recovered.screens.is_empty());
    let bak_path = dir.join("config.json.corrupt.bak");
    assert!(bak_path.exists());

    // 3. Atomic save leaves no leftover .tmp* file
    svc.save(&recovered).unwrap();
    let has_tmp = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().contains(".tmp"));
    assert!(!has_tmp, "leftover temporary file after atomic save");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn battery_alert_respects_charging_and_per_device_thresholds() {
    let snap = HardwareSnapshot {
        peripherals: vec![
            PeripheralState {
                id: "incott:522c".to_string(),
                default_name: "Incott G23 V2 Pro".to_string(),
                driver_id: "incott".to_string(),
                kind: PeripheralKind::Mouse,
                connection: ConnectionKind::Dongle24Ghz,
                status: DeviceStatus::Charging,
                capabilities: PeripheralCapabilities::BATTERY | PeripheralCapabilities::CHARGING,
                battery: Some(BatteryState::live(8, true)),
                dpi: None,
                updated_at: Utc::now(),
            },
            PeripheralState {
                id: "steelseries:2232".to_string(),
                default_name: "Arctis Nova 5".to_string(),
                driver_id: "steelseries".to_string(),
                kind: PeripheralKind::Headset,
                connection: ConnectionKind::Dongle24Ghz,
                status: DeviceStatus::Online,
                capabilities: PeripheralCapabilities::BATTERY,
                battery: Some(BatteryState::live(18, false)),
                dpi: None,
                updated_at: Utc::now(),
            },
        ],
        ..Default::default()
    };

    let mut cfg = rusty_engine_core::models::BatteryAlertConfig::default();
    // Default 15% should not fire (charging mouse is ignored, headset is 18%)
    assert!(!snap.evaluate_battery_alert(&cfg).is_active);

    // Per-device override of 20% for headset should trigger LowBattery alert
    cfg.per_device_thresholds
        .insert("steelseries:2232".to_string(), 20);
    let alert = snap.evaluate_battery_alert(&cfg);
    assert!(alert.is_active);
    assert_eq!(alert.kind, AlertKind::LowBattery);
    assert!(alert.detail.contains("18%"));
}

/// Guards against English-only UI: user-visible egui widgets in the editor must go through `Localizer`.
#[test]
fn editor_gui_has_no_hardcoded_visible_labels() {
    let src = include_str!("../../rusty-engine-app/src/gui.rs");
    let allowed = [
        "GPU",
        "Language / Jazyk / Sprache / Język / Мова",
        "X",
        "RustyEngine",
        "⏭",
        "⏮",
        "▶",
        "⏸",
        "°C",
        "°F",
        "KB/s & MB/s",
        "Kbps & Mbps",
    ];

    // Collapse whitespace across lines so rustfmt multi-line calls like `ui.checkbox(\n &mut x,\n "Text")`
    // are scanned just like single-line calls.
    let collapsed: String = src.split_whitespace().collect::<Vec<_>>().join(" ");

    let direct_needles = [
        ".label(\"",
        ".label( \"",
        ".button(\"",
        ".button( \"",
        ".small_button(\"",
        ".heading(\"",
        ".strong(\"",
        "from_label(\"",
        ".text(\"",
        "RichText::new(\"",
        "Button::new(\"",
        "status_toast = Some(\"",
    ];
    let mut offenders = Vec::new();
    for needle in direct_needles {
        let mut rest = collapsed.as_str();
        while let Some(pos) = rest.find(needle) {
            let after = &rest[pos + needle.len()..];
            if let Some(end) = after.find('"') {
                let lit = &after[..end];
                if lit.chars().any(char::is_alphabetic) && !allowed.contains(&lit) {
                    offenders.push(format!("{needle}{lit:?}"));
                }
            }
            rest = after;
        }
    }

    // Check 2-arg and 3-arg widgets whose last string argument is a visible label:
    // `.checkbox(&mut x, "...")`, `.selectable_label(cond, "...")`, `.selectable_value(&mut x, val, "...")`
    for widget in [".checkbox(", ".selectable_label(", ".selectable_value("] {
        let mut rest = collapsed.as_str();
        while let Some(pos) = rest.find(widget) {
            let after = &rest[pos + widget.len()..];
            // Find matching closing paren (depth-aware for nested calls like Localizer::get(...))
            let mut depth = 1usize;
            let mut end_idx = None;
            for (i, ch) in after.char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end_idx = Some(i);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(ei) = end_idx {
                let args = &after[..ei];
                // Take the final comma-separated top-level argument
                let mut d = 0usize;
                let mut last_comma = 0usize;
                for (i, ch) in args.char_indices() {
                    match ch {
                        '(' | '[' | '{' => d += 1,
                        ')' | ']' | '}' => d = d.saturating_sub(1),
                        ',' if d == 0 => last_comma = i + 1,
                        _ => {}
                    }
                }
                let last_arg = args[last_comma..].trim().trim_end_matches(',').trim();
                if last_arg.starts_with('"') && last_arg.ends_with('"') && last_arg.len() >= 2 {
                    let lit = &last_arg[1..last_arg.len() - 1];
                    if lit.chars().any(char::is_alphabetic) && !allowed.contains(&lit) {
                        offenders.push(format!("{widget}... {lit:?})"));
                    }
                }
            }
            rest = after;
        }
    }

    assert!(
        offenders.is_empty(),
        "hard-coded UI strings: {offenders:#?}"
    );
}
