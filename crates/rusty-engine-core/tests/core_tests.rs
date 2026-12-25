use std::sync::{Arc, Mutex};

use chrono::{Duration, Utc};
use rusty_engine_core::config::{ConfigPresets, ConfigService};
use rusty_engine_core::gamesense::{GameSenseClientApi, GameSenseConnectionState, GameSenseStatus};
use rusty_engine_core::hardware::{MetricFormatter, MetricHistoryStore, NetworkAdapterNames};
use rusty_engine_core::localization::{AppLanguage, Localizer, ScreenNames};
use rusty_engine_core::models::{
    AlertKind, AlertStatus, AppConfig, HardwareSnapshot, LayoutTemplate, MetricType,
    OledDeviceProfile, OledDeviceSpec, OledRenderMode, ScreenConfig, TemperatureUnit,
    WidgetSlotConfig,
};
use rusty_engine_core::peripherals::{
    BatteryState, ConnectionKind, DeviceStatus, MouseDpiState, PeripheralCapabilities,
    PeripheralKind, PeripheralState,
};
use rusty_engine_core::rendering::{OledRenderer, PixelCanvas};
use rusty_engine_core::scheduler::{ScreenSchedulerService, SnapshotProvider};

#[test]
fn locales_have_full_key_parity_across_en_pl_uk() {
    let en = Localizer::map_for(AppLanguage::En);
    let pl = Localizer::map_for(AppLanguage::Pl);
    let uk = Localizer::map_for(AppLanguage::Uk);

    assert!(en.len() >= 230);
    assert_eq!(en.len(), pl.len(), "PL locale has extra or missing keys");
    assert_eq!(en.len(), uk.len(), "UK locale has extra or missing keys");
    for key in en.keys() {
        assert!(pl.contains_key(key), "Missing PL key: {key}");
        assert!(uk.contains_key(key), "Missing UK key: {key}");
    }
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
    assert!(cfg.pill_widget.enabled);
    assert!(cfg.peripherals.enable_bluetooth);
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
        "Language / Język / Мова",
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
