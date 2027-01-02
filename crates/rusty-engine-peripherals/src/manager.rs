use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusty_engine_core::config::ConfigService;
use rusty_engine_core::models::PeripheralsConfig;
use rusty_engine_core::peripherals::{DeviceStatus, PeripheralState};

use crate::cache::PeripheralCache;
use crate::hid_transport::{HidDeviceInfo, HidTransport, PlatformHidTransport};
use crate::protocols::{
    controllers, incott, logitech, oem_families, razer, steelseries, universal,
};

/// Coordinates all peripheral providers (USB HID 2.4GHz/USB, Bluetooth PnP & BLE BAS, XInput/Controllers),
/// deduplicates claimed VID/PIDs, enforces safe polling intervals, and maintains RAM + disk sleep cache.
pub struct PeripheralManager {
    transport: Arc<dyn HidTransport>,
    cache: Mutex<PeripheralCache>,
    incott_session: Mutex<incott::IncottSessionState>,
    last_slow_poll: Mutex<Option<Instant>>,
    last_bt_poll: Mutex<Option<Instant>>,
    latest_bt: Mutex<Vec<PeripheralState>>,
    latest_slow: Mutex<Vec<PeripheralState>>,
    latest_all: Mutex<Vec<PeripheralState>>,
}

impl PeripheralManager {
    pub fn new(cache_path: Option<PathBuf>) -> Self {
        let path = cache_path
            .unwrap_or_else(|| ConfigService::default_app_data_dir().join("peripheral_cache.json"));
        Self::with_transport(Arc::new(PlatformHidTransport::new()), path)
    }

    pub fn with_transport(transport: Arc<dyn HidTransport>, cache_path: PathBuf) -> Self {
        Self {
            transport,
            cache: Mutex::new(PeripheralCache::load(cache_path)),
            incott_session: Mutex::new(incott::IncottSessionState::default()),
            last_slow_poll: Mutex::new(None),
            last_bt_poll: Mutex::new(None),
            latest_bt: Mutex::new(Vec::new()),
            latest_slow: Mutex::new(Vec::new()),
            latest_all: Mutex::new(Vec::new()),
        }
    }

    pub fn latest_snapshot(&self) -> Vec<PeripheralState> {
        self.latest_all
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn flush_cache(&self) {
        if let Ok(mut c) = self.cache.lock() {
            let _ = c.flush();
        }
    }

    /// Runs one complete polling pass across Tier 1 (Incott, SteelSeries, Logitech, Razer),
    /// Tier 2 (OEM 2.4 GHz), Controllers, and Tier 0 (Universal Bluetooth / BLE BAS / Standard HID).
    pub fn poll_once(&self, cfg: &PeripheralsConfig, force_all: bool) -> Vec<PeripheralState> {
        if !cfg.enabled {
            return Vec::new();
        }
        let hid_devices = self.transport.enumerate();
        let mut by_id: HashMap<String, PeripheralState> = HashMap::new();
        let mut claimed_vid_pids: Vec<(u16, u16)> = Vec::new();

        let now = Instant::now();
        let allow_slow = force_all
            || self
                .last_slow_poll
                .lock()
                .ok()
                .and_then(|g| *g)
                .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(300));
        let allow_bt = force_all
            || self
                .last_bt_poll
                .lock()
                .ok()
                .and_then(|g| *g)
                .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(45));

        if cfg.enable_hid_24ghz {
            // 1. Incott G23 V2 Pro (priority mouse: persistent 8K handle, live DPI + anti-sleep cache)
            {
                let mut session = self
                    .incott_session
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                for dev in incott::poll_incott_devices(
                    self.transport.as_ref(),
                    &hid_devices,
                    cfg.incott_li_ion_curve,
                    &mut session,
                ) {
                    claimed_vid_pids.push((incott::VENDOR_PIXART, incott::PID_WIRELESS_DONGLE));
                    claimed_vid_pids.push((incott::VENDOR_PIXART, incott::PID_USB_CABLE));
                    by_id.insert(dev.id.clone(), dev);
                }
            }

            // 2. SteelSeries (Arctis Nova 5/5X + full Nova/Arctis/Aerox/Apex family)
            for dev in steelseries::poll_steelseries_devices(self.transport.as_ref(), &hid_devices)
            {
                if let Some(pid_hex) = dev.id.split(':').nth(1)
                    && let Ok(pid) = u16::from_str_radix(pid_hex, 16)
                {
                    claimed_vid_pids.push((steelseries::VENDOR_STEELSERIES, pid));
                }
                by_id.insert(dev.id.clone(), dev);
            }

            // 3. Logitech HID++ 2.0 (mice w/ DPI, keyboards, headsets)
            for dev in logitech::poll_logitech_devices(self.transport.as_ref(), &hid_devices) {
                if let Some(pid_hex) = dev.id.split(':').nth(1)
                    && let Ok(pid) = u16::from_str_radix(pid_hex, 16)
                {
                    claimed_vid_pids.push((logitech::VENDOR_LOGITECH, pid));
                }
                by_id.insert(dev.id.clone(), dev);
            }

            // 4. Razer HID (mice w/ DPI, keyboards, headsets)
            let mut slow_snapshot = Vec::new();
            for dev in razer::poll_razer_devices(self.transport.as_ref(), &hid_devices, allow_slow)
            {
                if let Some(pid_hex) = dev.id.split(':').nth(1)
                    && let Ok(pid) = u16::from_str_radix(pid_hex, 16)
                {
                    claimed_vid_pids.push((razer::VENDOR_RAZER, pid));
                    if allow_slow && razer::is_razer_rate_limited_headset(pid) {
                        slow_snapshot.push(dev.clone());
                    }
                }
                by_id.insert(dev.id.clone(), dev);
            }

            // 5. Tier 2 Community OEM families (Corsair, HyperX, ASUS ROG, CompX, Rongyuan, Xenta, SONiX)
            let oem_list = oem_families::poll_oem_family_devices(
                self.transport.as_ref(),
                &hid_devices,
                allow_slow,
            );
            for dev in &oem_list {
                claim_id_vid_pid(&dev.id, &mut claimed_vid_pids);
            }
            if allow_slow {
                slow_snapshot.extend(
                    oem_list
                        .iter()
                        .filter(|d| is_slow_oem_device_id(&d.id))
                        .cloned(),
                );
                if let Ok(mut guard) = self.last_slow_poll.lock() {
                    *guard = Some(now);
                }
                if let Ok(mut guard) = self.latest_slow.lock() {
                    *guard = slow_snapshot;
                }
            }
            for dev in oem_list {
                by_id.insert(dev.id.clone(), dev);
            }
            if !allow_slow && let Ok(guard) = self.latest_slow.lock() {
                for dev in guard.iter() {
                    claim_id_vid_pid(&dev.id, &mut claimed_vid_pids);
                    if dev.id.starts_with("razer:")
                        && let Some(pid_hex) = dev.id.split(':').nth(1)
                        && let Ok(pid) = u16::from_str_radix(pid_hex, 16)
                    {
                        claimed_vid_pids.push((razer::VENDOR_RAZER, pid));
                    }
                    by_id.entry(dev.id.clone()).or_insert_with(|| dev.clone());
                }
            }
        }

        // 6. Game Controllers (Sony DualSense/DS4, Nintendo Switch, XInput Xbox)
        if cfg.enable_controllers {
            for dev in controllers::poll_hid_controllers(self.transport.as_ref(), &hid_devices) {
                claim_id_vid_pid(&dev.id, &mut claimed_vid_pids);
                by_id.insert(dev.id.clone(), dev);
            }
            for dev in controllers::poll_xinput_controllers() {
                by_id.entry(dev.id.clone()).or_insert(dev);
            }
        }

        // 7. Tier 0 Universal Bluetooth (PnP connected-only + BLE GATT BAS)
        if cfg.enable_bluetooth {
            if allow_bt {
                let mut bt_found = universal::poll_windows_bluetooth_pnp();
                let existing_names: Vec<String> = bt_found
                    .iter()
                    .map(|d| d.default_name.clone())
                    .chain(by_id.values().map(|d| d.default_name.clone()))
                    .collect();
                bt_found.extend(universal::poll_windows_ble_gatt_battery(&existing_names));

                if let Ok(mut guard) = self.last_bt_poll.lock() {
                    *guard = Some(now);
                }
                if let Ok(mut guard) = self.latest_bt.lock() {
                    *guard = bt_found;
                }
            }

            if let Ok(guard) = self.latest_bt.lock() {
                for dev in guard.iter() {
                    by_id.entry(dev.id.clone()).or_insert_with(|| dev.clone());
                }
            }
        }

        // 8. Tier 0 Standard USB HID Battery fallback (only for unclaimed devices)
        if cfg.enable_hid_24ghz {
            for dev in universal::poll_standard_hid_battery(
                self.transport.as_ref(),
                &hid_devices,
                &claimed_vid_pids,
            ) {
                by_id.entry(dev.id.clone()).or_insert(dev);
            }
        }

        // 9. Apply RAM + disk cache hydration (keeps sleeping devices from ever showing 0% / ??%)
        let mut results: Vec<PeripheralState> = by_id.into_values().collect();
        if let Ok(mut cache) = self.cache.lock() {
            for state in &mut results {
                let has_live_battery = state
                    .battery
                    .as_ref()
                    .is_some_and(|b| !b.is_cached && b.effective_percent().is_some());
                let has_live_dpi = state.dpi.is_some();

                if has_live_battery || has_live_dpi {
                    cache.record_live(state);
                }

                // Hydrate sleeping mice or headsets (when user enabled keep_cached_when_headset_off)
                let should_hydrate = state.status == DeviceStatus::Asleep
                    || (state.status == DeviceStatus::Offline && cfg.keep_cached_when_headset_off)
                    || state.dpi.is_none();

                if should_hydrate {
                    if state.status == DeviceStatus::Asleep
                        || (state.status == DeviceStatus::Offline
                            && cfg.keep_cached_when_headset_off)
                    {
                        cache.hydrate_asleep(state);
                    } else if state.dpi.is_none()
                        && let Some(cached) = cache.get(&state.id)
                        && let Some(dx) = cached.dpi_x
                    {
                        state.dpi = Some(rusty_engine_core::peripherals::MouseDpiState {
                            dpi_x: dx,
                            dpi_y: cached.dpi_y,
                            stage: cached.dpi_stage,
                            polling_rate_hz: cached.polling_rate_hz,
                            changed_at_ms: 0,
                        });
                    }
                }
            }
            cache.flush_if_needed();
        }

        results.sort_by(|a, b| a.id.cmp(&b.id));
        if let Ok(mut guard) = self.latest_all.lock() {
            *guard = results.clone();
        }
        results
    }

    /// Generates an anonymized diagnostic report of all enumerated HID collections & detected peripherals
    /// so users can easily submit GitHub issues to add new devices.
    pub fn generate_diagnostic_report(&self) -> String {
        let mut out = String::from("=== RustyEngine Peripheral Diagnostic Report ===\n");
        let detected = self.latest_snapshot();
        out.push_str(&format!("Detected peripherals: {}\n", detected.len()));
        for dev in &detected {
            out.push_str(&format!(
                "  - [{}] {} ({:?}, {:?}, {:?}) bat={:?}% cached={} dpi={:?} via={}\n",
                dev.id,
                dev.default_name,
                dev.kind,
                dev.connection,
                dev.status,
                dev.effective_battery_percent(),
                dev.battery.as_ref().is_some_and(|b| b.is_cached),
                dev.dpi.as_ref().map(|d| d.dpi_x),
                dev.driver_id
            ));
        }

        let hid = self.transport.enumerate();
        out.push_str(&format!("\nEnumerated HID collections: {}\n", hid.len()));
        for d in hid.iter().take(120) {
            out.push_str(&format!(
                "  VID={:04X} PID={:04X} UP={:04X} U={:04X} IF={:?} IN={} OUT={} FEAT={} prod={:?}\n",
                d.vendor_id,
                d.product_id,
                d.usage_page,
                d.usage,
                d.interface_number,
                d.input_report_len,
                d.output_report_len,
                d.feature_report_len,
                d.product_string
            ));
        }
        out
    }

    pub fn enumerate_raw_hid(&self) -> Vec<HidDeviceInfo> {
        self.transport.enumerate()
    }
}

fn is_slow_oem_device_id(id: &str) -> bool {
    id.starts_with("sonix:") || id.starts_with("compx:3554:")
}

fn claim_id_vid_pid(id: &str, claimed: &mut Vec<(u16, u16)>) {
    let parts: Vec<&str> = id.split(':').collect();
    match parts.as_slice() {
        [_, vid_hex, pid_hex] => {
            if let (Ok(vid), Ok(pid)) = (
                u16::from_str_radix(vid_hex, 16),
                u16::from_str_radix(pid_hex, 16),
            ) {
                claimed.push((vid, pid));
            }
        }
        [prefix, pid_hex] => {
            let Ok(pid) = u16::from_str_radix(pid_hex, 16) else {
                return;
            };
            match *prefix {
                "corsair" => claimed.push((oem_families::VENDOR_CORSAIR, pid)),
                "hyperx" => {
                    claimed.push((oem_families::VENDOR_HYPERX_HP, pid));
                    claimed.push((oem_families::VENDOR_HYPERX_KINGSTON, pid));
                }
                "asus-rog" => claimed.push((oem_families::VENDOR_ASUS_ROG, pid)),
                "rongyuan" => claimed.push((oem_families::VENDOR_RONGYUAN, pid)),
                "xenta" => claimed.push((oem_families::VENDOR_XENTA, pid)),
                "sonix" => claimed.push((oem_families::VENDOR_SONIX, pid)),
                _ => {}
            }
        }
        _ => {}
    }
}
