use std::sync::{Arc, Mutex};
use std::time::Duration;

use ed25519_dalek::{Signer, SigningKey};
use rand_core::{OsRng, RngCore};
use rusty_engine_core::config::ConfigPresets;
use rusty_engine_core::models::PeripheralsConfig;
use rusty_engine_core::updater::{decode_hex_bytes, encode_hex_lower, verify_ed25519_signature};
use rusty_engine_peripherals::PeripheralManager;
use rusty_engine_telemetry::TelemetryService;

fn print_help() {
    println!("RustyEngine Probe CLI v{}", env!("CARGO_PKG_VERSION"));
    println!("Usage:");
    println!(
        "  rusty-engine-probe --list             List detected wireless peripherals (HID / BT / Controllers)"
    );
    println!(
        "  rusty-engine-probe --watch            Continuously watch peripheral battery & live DPI"
    );
    println!(
        "  rusty-engine-probe --dump             Print anonymized HID & peripheral diagnostic report"
    );
    println!(
        "  rusty-engine-probe --sensors          Print live PC telemetry (Ryzen/Intel, NVIDIA NVML, RAM, Net)"
    );
    println!("  rusty-engine-probe --json             Output current peripherals snapshot as JSON");
    println!(
        "  rusty-engine-probe --keygen-release   Generate an Ed25519 keypair for release signing"
    );
    println!(
        "  rusty-engine-probe --sign-file <in> --out <sig>   Sign a file using RUSTY_ENGINE_SIGNING_KEY env var"
    );
    println!(
        "  rusty-engine-probe --verify-sig <in> --sig <sig> --pubkey <hex>   Verify an Ed25519 file signature"
    );
}

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return;
    }

    if args.iter().any(|a| a == "--keygen-release") {
        let mut secret = [0u8; 32];
        OsRng.fill_bytes(&mut secret);
        let signing_key = SigningKey::from_bytes(&secret);
        let pub_hex = encode_hex_lower(signing_key.verifying_key().as_bytes());
        let sec_hex = encode_hex_lower(&secret);
        println!("=== RustyEngine Ed25519 Release Signing Keypair ===");
        println!("GitHub Actions Variable (RELEASE_SIGNING_PUBLIC_KEY):  {pub_hex}");
        println!("GitHub Actions Secret   (RELEASE_SIGNING_PRIVATE_KEY): {sec_hex}");
        println!("Keep the private key strictly in GitHub Secrets and never commit it to git.");
        return;
    }

    if let Some(in_path) = arg_value(&args, "--sign-file") {
        let out_path = arg_value(&args, "--out").unwrap_or_else(|| format!("{in_path}.sig"));
        let Ok(key_hex) = std::env::var("RUSTY_ENGINE_SIGNING_KEY") else {
            eprintln!("Error: RUSTY_ENGINE_SIGNING_KEY environment variable is not set.");
            std::process::exit(1);
        };
        let secret = match decode_hex_bytes::<32>(&key_hex) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("Error: invalid RUSTY_ENGINE_SIGNING_KEY: {e}");
                std::process::exit(1);
            }
        };
        let data = match std::fs::read(&in_path) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("Error reading '{in_path}': {e}");
                std::process::exit(1);
            }
        };
        let signing_key = SigningKey::from_bytes(&secret);
        let sig_hex = encode_hex_lower(&signing_key.sign(&data).to_bytes());
        if let Err(e) = std::fs::write(&out_path, format!("{sig_hex}\n")) {
            eprintln!("Error writing '{out_path}': {e}");
            std::process::exit(1);
        }
        println!("Signed '{in_path}' -> '{out_path}'");
        return;
    }

    if let Some(in_path) = arg_value(&args, "--verify-sig") {
        let sig_path = arg_value(&args, "--sig").unwrap_or_else(|| format!("{in_path}.sig"));
        let Some(pubkey_hex) = arg_value(&args, "--pubkey") else {
            eprintln!("Error: --pubkey <64-hex-chars> is required.");
            std::process::exit(1);
        };
        let data = match std::fs::read(&in_path) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("Error reading '{in_path}': {e}");
                std::process::exit(1);
            }
        };
        let sig_hex = match std::fs::read_to_string(&sig_path) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("Error reading '{sig_path}': {e}");
                std::process::exit(1);
            }
        };
        match verify_ed25519_signature(&data, &sig_hex, &pubkey_hex) {
            Ok(()) => {
                println!("Signature OK: '{in_path}'");
                return;
            }
            Err(e) => {
                eprintln!("Signature verification FAILED: {e}");
                std::process::exit(1);
            }
        }
    }

    let manager = PeripheralManager::new(None);
    let cfg = PeripheralsConfig::default();

    if args.iter().any(|a| a == "--dump") {
        let _ = manager.poll_once(&cfg, true);
        println!("{}", manager.generate_diagnostic_report());
        return;
    }

    if args.iter().any(|a| a == "--sensors") {
        let as_json = args.iter().any(|a| a == "--json");
        let periph = Arc::new(Mutex::new(manager.poll_once(&cfg, true)));
        let telemetry = TelemetryService::new(periph);
        let app_cfg = ConfigPresets::create_default();
        // Second sample after brief delay for accurate CPU/net/RAPL delta
        let _ = telemetry.capture(&app_cfg);
        std::thread::sleep(Duration::from_millis(500));
        let snap = telemetry.capture(&app_cfg);

        if as_json {
            let out = serde_json::json!({
                "pawnioInstalled": TelemetryService::is_pawnio_installed(),
                "cpuLoadPercent": snap.cpu_load_percent,
                "cpuTempC": snap.cpu_temp_c,
                "cpuClockMhz": snap.cpu_clock_mhz,
                "cpuPowerWatts": snap.cpu_power_watts,
                "gpuName": snap.gpu_name,
                "gpuLoadPercent": snap.gpu_load_percent,
                "gpuTempC": snap.gpu_temp_c,
                "gpuVramUsedMb": snap.gpu_vram_used_mb,
                "gpuVramTotalMb": snap.gpu_vram_total_mb,
                "gpuVramPercent": snap.gpu_vram_percent,
                "gpuPowerWatts": snap.gpu_power_watts,
                "gpuFanPercent": snap.gpu_fan_percent,
                "ramPercent": snap.ram_percent,
                "ramUsedGb": snap.ram_used_gb,
                "ramTotalGb": snap.ram_total_gb(),
                "storageDrive": snap.active_storage_drive,
                "storageTempC": snap.storage_temp_c,
                "storageFreePercent": snap.storage_free_percent,
                "sensorCount": snap.all_sensors.len(),
                "sensors": snap.all_sensors,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".to_string())
            );
            return;
        }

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
