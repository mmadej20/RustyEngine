use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusty_engine_core::config::ConfigPresets;
use rusty_engine_core::models::PeripheralsConfig;
use rusty_engine_peripherals::PeripheralManager;
use rusty_engine_telemetry::TelemetryService;

fn print_help() {
    println!("RustyEngine Probe CLI v{}", env!("CARGO_PKG_VERSION"));
    println!("Usage:");
    println!(
        "  rusty-engine-probe --list       List detected wireless peripherals (HID / BT / Controllers)"
    );
    println!("  rusty-engine-probe --watch      Continuously watch peripheral battery & live DPI");
    println!(
        "  rusty-engine-probe --dump       Print anonymized HID & peripheral diagnostic report"
    );
    println!(
        "  rusty-engine-probe --sensors    Print live PC telemetry (Ryzen/Intel, NVIDIA NVML, RAM, Net)"
    );
    println!("  rusty-engine-probe --json       Output current peripherals snapshot as JSON");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return;
    }

    let manager = PeripheralManager::new(None);
    let cfg = PeripheralsConfig::default();

    if args.iter().any(|a| a == "--dump") {
        let _ = manager.poll_once(&cfg, true);
        println!("{}", manager.generate_diagnostic_report());
        return;
    }

    if args.iter().any(|a| a == "--sensors") {
        let periph = Arc::new(Mutex::new(manager.poll_once(&cfg, true)));
        let telemetry = TelemetryService::new(periph);
        let app_cfg = ConfigPresets::create_default();
        // Second sample after brief delay for accurate CPU/net/RAPL delta
        let _ = telemetry.capture(&app_cfg);
        std::thread::sleep(Duration::from_millis(500));
        let snap = telemetry.capture(&app_cfg);

        println!("=== RustyEngine Telemetry Snapshot ===");
        println!(
            "PawnIO installed: {}",
            TelemetryService::is_pawnio_installed()
        );
        println!(
            "CPU: load={:?}% temp={:?}°C clock={:?}MHz power={:?}W",
            snap.cpu_load_percent, snap.cpu_temp_c, snap.cpu_clock_mhz, snap.cpu_power_watts
        );
        println!(
            "GPU ({:?}): load={:?}% temp={:?}°C vram={:?}/{:?}MB ({:?}%) power={:?}W fan={:?}%",
            snap.gpu_name,
            snap.gpu_load_percent,
            snap.gpu_temp_c,
            snap.gpu_vram_used_mb,
            snap.gpu_vram_total_mb,
            snap.gpu_vram_percent,
            snap.gpu_power_watts,
            snap.gpu_fan_percent
        );
        println!(
            "RAM: {:?}% ({:?}/{:?} GB)",
            snap.ram_percent,
            snap.ram_used_gb,
            snap.ram_total_gb()
        );
        println!(
            "Storage ({:?}): temp={:?}°C free={:?}%",
            snap.active_storage_drive, snap.storage_temp_c, snap.storage_free_percent
        );
        println!("Total sensors in catalog: {}", snap.all_sensors.len());
        return;
    }

    if args.iter().any(|a| a == "--json") {
        let list = manager.poll_once(&cfg, true);
        println!(
            "{}",
            serde_json::to_string_pretty(&list).unwrap_or_else(|_| "[]".to_string())
        );
        return;
    }

    if args.iter().any(|a| a == "--watch") {
        println!("Watching peripherals (Ctrl+C to stop)...");
        loop {
            let list = manager.poll_once(&cfg, false);
            println!(
                "--- {} ({} device(s)) ---",
                chrono::Local::now().format("%H:%M:%S"),
                list.len()
            );
            for dev in &list {
                let bat = dev
                    .effective_battery_percent()
                    .map(|p| {
                        let chg = if dev.is_charging() { "+" } else { "" };
                        let cached = if dev.battery.as_ref().is_some_and(|b| b.is_cached) {
                            " [cached]"
                        } else {
                            ""
                        };
                        format!("{p}%{chg}{cached}")
                    })
                    .unwrap_or_else(|| "--".to_string());
                let dpi = dev
                    .dpi
                    .as_ref()
                    .map(|d| match d.polling_rate_hz {
                        Some(hz) => format!(" | {} DPI ({hz} Hz)", d.dpi_x),
                        None => format!(" | {} DPI", d.dpi_x),
                    })
                    .unwrap_or_default();
                println!(
                    "  [{:?}] {} ({}) => {} ({:?}){}",
                    dev.kind,
                    dev.default_name,
                    dev.connection.display_label(),
                    bat,
                    dev.status,
                    dpi
                );
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    }

    // Default: --list
    let list = manager.poll_once(&cfg, true);
    if list.is_empty() {
        println!("No supported wireless peripherals detected.");
    } else {
        for dev in &list {
            println!(
                "{} | {:?} | {} | {:?} | bat={:?}% | dpi={:?}",
                dev.id,
                dev.kind,
                dev.default_name,
                dev.status,
                dev.effective_battery_percent(),
                dev.dpi.as_ref().map(|d| d.dpi_x)
            );
        }
    }
}
