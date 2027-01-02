use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Local;
use rusty_engine_core::hardware::NetworkAdapterNames;
use rusty_engine_core::models::{AppConfig, HardwareSnapshot, SensorInfo};
use rusty_engine_core::peripherals::PeripheralState;
use rusty_engine_core::scheduler::SnapshotProvider;
use sysinfo::{Disks, Networks, System};

use crate::cpu_load::CpuLoadSampler;
use crate::gpu::{GpuReading, select_gpu};
use crate::hwinfo_shm;
use crate::igcl::IgclReader;
use crate::nvml::NvmlReader;
use crate::pawnio::{self, CpuVendor, PawnIoClient};
use crate::perf_counters::{CpuPerformanceCounter, GpuMemoryCounter};
use crate::windows_native::{self, DiskIdleSample};

/// How long to wait before reopening the Intel library after it stopped answering.
const INTEL_GPU_RETRY: Duration = Duration::from_secs(30);

/// Intel GPU reader that survives a graphics driver update while the app is running.
struct IntelGpu {
    reader: Option<IgclReader>,
    memory: Option<GpuMemoryCounter>,
    /// Set only after a reader that worked has failed, so PCs without an Intel GPU never retry.
    retry_at: Option<Instant>,
}

impl IntelGpu {
    fn open() -> Self {
        let reader = IgclReader::try_new();
        let memory = reader.as_ref().and_then(|_| GpuMemoryCounter::open());
        Self {
            reader,
            memory,
            retry_at: None,
        }
    }

    fn read_all(&mut self) -> Vec<GpuReading> {
        if self.retry_at.is_some_and(|t| Instant::now() >= t) {
            *self = Self::open();
            if self.reader.is_none() {
                self.retry_at = Some(Instant::now() + INTEL_GPU_RETRY);
            }
        }
        let Some(reader) = self.reader.as_mut() else {
            return Vec::new();
        };
        match reader.read_all(self.memory.as_ref()) {
            Some(list) => list,
            None => {
                self.reader = None;
                self.retry_at = Some(Instant::now() + INTEL_GPU_RETRY);
                Vec::new()
            }
        }
    }
}

pub struct TelemetryService {
    sys: Mutex<System>,
    cpu_sampler: CpuLoadSampler,
    cpu_brand: String,
    cpu_performance: Option<CpuPerformanceCounter>,
    cpu_base_mhz: Option<f32>,
    last_disk_idle: Mutex<Option<DiskIdleSample>>,
    networks: Mutex<Networks>,
    disks: Mutex<Disks>,
    last_net_sample: Mutex<Instant>,
    nvml: Option<NvmlReader>,
    intel_gpu: Mutex<IntelGpu>,
    pawnio: Mutex<Option<PawnIoClient>>,
    peripherals_source: Arc<Mutex<Vec<PeripheralState>>>,
}

impl TelemetryService {
    pub fn new(peripherals_source: Arc<Mutex<Vec<PeripheralState>>>) -> Self {
        let mut sys = System::new();
        sys.refresh_memory();
        let cpu_brand = windows_native::read_cpu_brand().unwrap_or_else(|| {
            #[cfg(not(windows))]
            {
                sys.refresh_cpu_frequency();
                sys.cpus()
                    .first()
                    .map(|c| c.brand().trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "CPU".to_string())
            }
            #[cfg(windows)]
            {
                "CPU".to_string()
            }
        });
        let networks = Networks::new_with_refreshed_list();
        let disks = Disks::new_with_refreshed_list();
        let nvml = NvmlReader::try_new();
        let pawnio = PawnIoClient::try_open();

        Self {
            sys: Mutex::new(sys),
            cpu_sampler: CpuLoadSampler::new(),
            cpu_brand,
            cpu_performance: CpuPerformanceCounter::open(),
            cpu_base_mhz: windows_native::read_cpu_base_frequency_mhz(),
            last_disk_idle: Mutex::new(None),
            networks: Mutex::new(networks),
            disks: Mutex::new(disks),
            last_net_sample: Mutex::new(Instant::now()),
            nvml,
            intel_gpu: Mutex::new(IntelGpu::open()),
            pawnio: Mutex::new(pawnio),
            peripherals_source,
        }
    }

    pub fn is_pawnio_installed() -> bool {
        pawnio::is_pawnio_installed()
    }

    pub fn reload_driver(&self) {
        if let Ok(mut guard) = self.pawnio.lock() {
            *guard = PawnIoClient::try_open();
        }
    }

    pub fn capture(&self, config: &AppConfig) -> HardwareSnapshot {
        let mut all_sensors: Vec<SensorInfo> = Vec::with_capacity(64);

        // 1. CPU Load (GetSystemTimes), Frequency (base clock times the boost counter on Windows),
        //    and RAM via sysinfo (low overhead, no admin needed).
        let cpu_load = self.cpu_sampler.sample();
        let cpu_brand = self.cpu_brand.clone();
        let (cpu_clock_fallback, ram_percent, ram_used_gb, ram_avail_gb) = {
            let mut sys = self.sys.lock().unwrap_or_else(|e| e.into_inner());
            sys.refresh_memory();

            #[cfg(windows)]
            let avg_clock = match &self.cpu_performance {
                Some(counter) => self
                    .cpu_base_mhz
                    .zip(counter.percent_of_base())
                    .map(|(base, pct)| base * pct / 100.0),
                None => self.cpu_base_mhz,
            };
            #[cfg(not(windows))]
            let avg_clock = {
                sys.refresh_cpu_frequency();
                let freqs: Vec<f32> = sys
                    .cpus()
                    .iter()
                    .map(|c| c.frequency() as f32)
                    .filter(|&f| f > 100.0)
                    .collect();
                if freqs.is_empty() {
                    None
                } else {
                    Some(freqs.iter().sum::<f32>() / freqs.len() as f32)
                }
            };

            let total_bytes = sys.total_memory() as f64;
            let used_bytes = sys.used_memory() as f64;
            let avail_bytes = sys.available_memory() as f64;
            let gb = 1024.0 * 1024.0 * 1024.0;
            let pct = if total_bytes > 0.0 {
                Some(((used_bytes / total_bytes) * 100.0) as f32)
            } else {
                None
            };

            (
                avg_clock,
                pct,
                Some((used_bytes / gb) as f32),
                Some((avail_bytes / gb) as f32),
            )
        };

        // 2. PawnIO (AMD Ryzen SMN temp, Intel Core thermal sensor, RAPL power) + optional HWiNFO Shared Memory
        let pawn_reading = self
            .pawnio
            .lock()
            .ok()
            .and_then(|mut g| g.as_mut().map(PawnIoClient::read_cpu))
            .unwrap_or_default();

        let hwinfo = hwinfo_shm::read_hwinfo_shared_memory();
        let cpu_temp_c = pawn_reading
            .temp_c
            .or_else(|| hwinfo.as_ref().and_then(|h| h.cpu_temp_c));
        let cpu_power_watts = pawn_reading
            .package_power_watts
            .or_else(|| hwinfo.as_ref().and_then(|h| h.cpu_power_watts));
        let cpu_clock_mhz = pawn_reading.clock_mhz.or(cpu_clock_fallback);
        let motherboard_temp_c = hwinfo.as_ref().and_then(|h| h.motherboard_temp_c);
        let primary_fan_rpm = hwinfo.as_ref().and_then(|h| h.primary_fan_rpm);

        if let Some(v) = cpu_load {
            all_sensors.push(SensorInfo {
                identifier: "/cpu/load/total".to_string(),
                hardware_name: cpu_brand.clone(),
                hardware_type: "Cpu".to_string(),
                sensor_name: "CPU Total".to_string(),
                sensor_type: "Load".to_string(),
                value: Some(v),
                unit: "%".to_string(),
            });
        }
        if let Some(v) = cpu_temp_c {
            let (id, name) = match CpuVendor::detect() {
                Some(CpuVendor::Amd) => ("tctl", "CPU Package (Tctl/Tdie)"),
                _ => ("package", "CPU Package"),
            };
            all_sensors.push(SensorInfo {
                identifier: format!("/cpu/temperature/{id}"),
                hardware_name: cpu_brand.clone(),
                hardware_type: "Cpu".to_string(),
                sensor_name: name.to_string(),
                sensor_type: "Temperature".to_string(),
                value: Some(v),
                unit: "°C".to_string(),
            });
        }
        if let Some(v) = cpu_power_watts {
            all_sensors.push(SensorInfo {
                identifier: "/cpu/power/package".to_string(),
                hardware_name: cpu_brand.clone(),
                hardware_type: "Cpu".to_string(),
                sensor_name: "CPU Package".to_string(),
                sensor_type: "Power".to_string(),
                value: Some(v),
                unit: "W".to_string(),
            });
        }

        // 3. GPUs: NVIDIA via NVML, Intel Arc / integrated via IGCL. Without a choice by the user
        //    the card with the most dedicated memory wins over integrated graphics.
        let mut gpus: Vec<GpuReading> = self
            .nvml
            .as_ref()
            .map(NvmlReader::read_all)
            .unwrap_or_default();
        if let Ok(mut intel) = self.intel_gpu.lock() {
            gpus.extend(intel.read_all());
        }
        let gpu_devices: Vec<String> = gpus.iter().map(|g| g.name.clone()).collect();
        let best_gpu = select_gpu(&gpus, config.selected_gpu_name.as_deref());

        if let Some(g) = best_gpu {
            for (id, sensor_name, sensor_type, value, unit) in [
                ("/gpu/load/core", "GPU Core", "Load", g.load_percent, "%"),
                (
                    "/gpu/temperature/core",
                    "GPU Core",
                    "Temperature",
                    g.temp_c,
                    "°C",
                ),
                (
                    "/gpu/temperature/memory",
                    "GPU Memory",
                    "Temperature",
                    g.vram_temp_c,
                    "°C",
                ),
                ("/gpu/clock/core", "GPU Core", "Clock", g.clock_mhz, "MHz"),
                ("/gpu/power/total", "GPU Power", "Power", g.power_watts, "W"),
                ("/gpu/fan/rpm", "GPU Fan", "Fan", g.fan_rpm, "RPM"),
            ] {
                if let Some(v) = value {
                    all_sensors.push(SensorInfo {
                        identifier: id.to_string(),
                        hardware_name: g.name.clone(),
                        hardware_type: g.hardware_type.to_string(),
                        sensor_name: sensor_name.to_string(),
                        sensor_type: sensor_type.to_string(),
                        value: Some(v),
                        unit: unit.to_string(),
                    });
                }
            }
        }

        // 4. Network throughput (bytes/sec)
        let (net_down, net_up, active_net, visible_nets) = {
            let mut nets = self.networks.lock().unwrap_or_else(|e| e.into_inner());
            let mut last_t = self
                .last_net_sample
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let dt = last_t.elapsed().as_secs_f64().max(0.1);
            nets.refresh(false);
            *last_t = Instant::now();

            let mut raw_names = Vec::new();
            let mut candidates: Vec<(String, f32, f32)> = Vec::new();
            for (name, data) in nets.iter() {
                raw_names.push(name.clone());
                let down = (data.received() as f64 / dt) as f32;
                let up = (data.transmitted() as f64 / dt) as f32;
                candidates.push((name.clone(), down, up));
            }
            let visible = NetworkAdapterNames::select_visible(&raw_names);
            let chosen = select_network(&candidates, config.selected_network_interface.as_deref());
            (chosen.1, chosen.2, chosen.0, visible)
        };

        // 5. Storage free % + NVMe temp
        let preferred_drive = config.selected_storage_drive.as_deref().unwrap_or("");
        let (storage_free_percent, storage_drives, active_drive) = {
            let mut disks = self.disks.lock().unwrap_or_else(|e| e.into_inner());
            disks.refresh(false);
            let drives: Vec<String> = disks
                .iter()
                .map(|d| d.mount_point().to_string_lossy().to_string())
                .collect();
            let primary = disks
                .iter()
                .find(|d| {
                    d.mount_point()
                        .to_string_lossy()
                        .eq_ignore_ascii_case(preferred_drive)
                })
                .or_else(|| {
                    disks.iter().find(|d| {
                        let mp = d.mount_point().to_string_lossy();
                        mp.eq_ignore_ascii_case("C:\\") || mp == "/"
                    })
                })
                .or_else(|| disks.iter().next());
            let free_pct = primary.and_then(|d| {
                let total = d.total_space();
                if total > 0 {
                    Some((d.available_space() as f64 * 100.0 / total as f64) as f32)
                } else {
                    None
                }
            });
            let active = primary.map(|d| d.mount_point().to_string_lossy().to_string());
            (free_pct, drives, active)
        };
        let drive_letter = active_drive.as_deref().map(|d| d.trim_end_matches('\\'));
        let disk_number = drive_letter.and_then(windows_native::physical_drive_number);
        let storage_temp_c = disk_number.and_then(windows_native::read_drive_temp_c);
        let disk_idle = disk_number.and_then(windows_native::read_disk_idle);
        let storage_activity_percent = self.last_disk_idle.lock().ok().and_then(|mut last| {
            let previous = std::mem::replace(&mut *last, disk_idle);
            disk_idle?.busy_percent_since(&previous?)
        });
        let gpu_hot_spot_temp_c = hwinfo.as_ref().and_then(|h| h.gpu_hot_spot_temp_c);

        if let Some(hw) = hwinfo {
            all_sensors.extend(hw.sensors);
        }

        let peripherals = self
            .peripherals_source
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();

        let is_laptop = windows_native::is_laptop();
        HardwareSnapshot {
            timestamp: Local::now(),
            cpu_load_percent: cpu_load,
            cpu_temp_c,
            cpu_clock_mhz,
            cpu_power_watts,
            gpu_name: best_gpu.map(|g| g.name.clone()),
            gpu_load_percent: best_gpu.and_then(|g| g.load_percent),
            gpu_temp_c: best_gpu.and_then(|g| g.temp_c),
            gpu_hot_spot_temp_c, // only HWiNFO64 knows it: neither NVML nor IGCL exposes a hot spot
            gpu_vram_used_mb: best_gpu.and_then(|g| g.vram_used_mb),
            gpu_vram_total_mb: best_gpu.and_then(|g| g.vram_total_mb),
            gpu_vram_percent: best_gpu.and_then(|g| g.vram_percent),
            gpu_power_watts: best_gpu.and_then(|g| g.power_watts),
            gpu_fan_rpm: best_gpu.and_then(|g| g.fan_rpm),
            gpu_fan_percent: best_gpu.and_then(|g| g.fan_percent),
            ram_percent,
            ram_used_gb,
            ram_available_gb: ram_avail_gb,
            network_download_bytes_per_sec: net_down,
            network_upload_bytes_per_sec: net_up,
            active_network_interface: active_net,
            storage_temp_c,
            storage_activity_percent,
            storage_free_percent,
            active_storage_drive: active_drive,
            motherboard_temp_c,
            primary_fan_rpm,
            battery_percent: is_laptop
                .then(windows_native::read_laptop_battery_percent)
                .flatten(),
            is_laptop,
            peripherals,
            all_sensors,
            gpu_devices,
            network_interfaces: visible_nets,
            storage_drives,
        }
    }
}

impl SnapshotProvider for TelemetryService {
    fn capture_snapshot(&self, config: &AppConfig) -> HardwareSnapshot {
        self.capture(config)
    }
}

fn select_network(
    candidates: &[(String, f32, f32)],
    preferred: Option<&str>,
) -> (Option<String>, Option<f32>, Option<f32>) {
    if candidates.is_empty() {
        return (None, None, None);
    }
    if let Some(pref) = preferred.filter(|s| !s.trim().is_empty())
        && let Some((n, d, u)) = candidates.iter().find(|c| c.0.eq_ignore_ascii_case(pref))
    {
        return (Some(n.clone()), Some(*d), Some(*u));
    }
    candidates
        .iter()
        .max_by(|a, b| {
            let a_loop = a.0.to_ascii_lowercase().contains("loopback") || a.0 == "lo";
            let b_loop = b.0.to_ascii_lowercase().contains("loopback") || b.0 == "lo";
            (!a_loop, (a.1 + a.2).to_bits()).cmp(&(!b_loop, (b.1 + b.2).to_bits()))
        })
        .map(|(n, d, u)| (Some(n.clone()), Some(*d), Some(*u)))
        .unwrap_or((None, None, None))
}

#[cfg(test)]
mod tests {
    use crate::pawnio::{decode_amd_smn_tctl_temp, decode_rapl_energy_unit};

    #[test]
    fn amd_zen5_smn_temperature_decodes_with_and_without_offset() {
        // 62.5°C = 500 steps of 0.125°C -> 500 << 21
        let raw = 500u32 << 21;
        assert_eq!(decode_amd_smn_tctl_temp(raw), Some(62.5));

        // With bit 19 (-49°C offset): 800 * 0.125 = 100.0 - 49.0 = 51.0°C
        let raw_offset = (800u32 << 21) | (1 << 19);
        assert_eq!(decode_amd_smn_tctl_temp(raw_offset), Some(51.0));
    }

    #[test]
    fn amd_rapl_energy_unit_decodes_esu_16() {
        // Typical Ryzen ESU = 16 -> 0.5^16 ≈ 15.258789 uJ
        let msr = 16u64 << 8;
        let unit = decode_rapl_energy_unit(msr);
        assert!((unit - 1.52587890625e-5).abs() < 1e-12);
    }
}
