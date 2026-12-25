use std::sync::{Arc, Mutex};
use std::time::Instant;

use chrono::Local;
use rusty_engine_core::hardware::NetworkAdapterNames;
use rusty_engine_core::models::{AppConfig, HardwareSnapshot, SensorInfo};
use rusty_engine_core::peripherals::PeripheralState;
use rusty_engine_core::scheduler::SnapshotProvider;
use sysinfo::{Disks, Networks, System};

use crate::cpu_load::CpuLoadSampler;
use crate::hwinfo_shm;
use crate::nvml::{NvidiaGpuReading, NvmlReader};
use crate::pawnio::{self, PawnIoClient};
use crate::windows_native;

pub struct TelemetryService {
    sys: Mutex<System>,
    cpu_sampler: CpuLoadSampler,
    cpu_brand: String,
    networks: Mutex<Networks>,
    disks: Mutex<Disks>,
    last_net_sample: Mutex<Instant>,
    nvml: Option<NvmlReader>,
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
        let pawnio = PawnIoClient::try_open_amd();

        Self {
            sys: Mutex::new(sys),
            cpu_sampler: CpuLoadSampler::new(),
            cpu_brand,
            networks: Mutex::new(networks),
            disks: Mutex::new(disks),
            last_net_sample: Mutex::new(Instant::now()),
            nvml,
            pawnio: Mutex::new(pawnio),
            peripherals_source,
        }
    }

    pub fn is_pawnio_installed() -> bool {
        pawnio::is_pawnio_installed()
    }

    pub fn reload_driver(&self) {
        if let Ok(mut guard) = self.pawnio.lock() {
            *guard = PawnIoClient::try_open_amd();
        }
    }

    pub fn capture(&self, config: &AppConfig) -> HardwareSnapshot {
        let mut all_sensors: Vec<SensorInfo> = Vec::with_capacity(64);

        // 1. CPU Load (GetSystemTimes), Frequency (CallNtPowerInformation on Windows — zero PDH!),
        //    and RAM via sysinfo (low overhead, no admin needed).
        let cpu_load = self.cpu_sampler.sample();
        let cpu_brand = self.cpu_brand.clone();
        let (cpu_clock_fallback, ram_percent, ram_used_gb, ram_avail_gb) = {
            let mut sys = self.sys.lock().unwrap_or_else(|e| e.into_inner());
            sys.refresh_memory();

            #[cfg(windows)]
            let avg_clock = windows_native::read_cpu_avg_frequency_mhz();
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

        // 2. PawnIO (AMD Ryzen 5 9600X Zen 5 SMN temp & RAPL power) + optional HWiNFO Shared Memory
        let pawn_reading = self
            .pawnio
            .lock()
            .ok()
            .and_then(|mut g| g.as_mut().map(PawnIoClient::read_amd_cpu))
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
            all_sensors.push(SensorInfo {
                identifier: "/cpu/temperature/tctl".to_string(),
                hardware_name: cpu_brand.clone(),
                hardware_type: "Cpu".to_string(),
                sensor_name: "CPU Package (Tctl/Tdie)".to_string(),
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

        // 3. NVIDIA GPU via NVML (RTX 5060 Ti 16GB — automatically prioritized over integrated GPU)
        let nvidia_gpus: Vec<NvidiaGpuReading> = self
            .nvml
            .as_ref()
            .map(NvmlReader::read_all)
            .unwrap_or_default();
        let gpu_devices: Vec<String> = nvidia_gpus.iter().map(|g| g.name.clone()).collect();
        let best_gpu = select_gpu(&nvidia_gpus, config.selected_gpu_name.as_deref());

        if let Some(g) = &best_gpu {
            if let Some(v) = g.load_percent {
                all_sensors.push(SensorInfo {
                    identifier: "/gpu/load/core".to_string(),
                    hardware_name: g.name.clone(),
                    hardware_type: "GpuNvidia".to_string(),
                    sensor_name: "GPU Core".to_string(),
                    sensor_type: "Load".to_string(),
                    value: Some(v),
                    unit: "%".to_string(),
                });
            }
            if let Some(v) = g.temp_c {
                all_sensors.push(SensorInfo {
                    identifier: "/gpu/temperature/core".to_string(),
                    hardware_name: g.name.clone(),
                    hardware_type: "GpuNvidia".to_string(),
                    sensor_name: "GPU Core".to_string(),
                    sensor_type: "Temperature".to_string(),
                    value: Some(v),
                    unit: "°C".to_string(),
                });
            }
            if let Some(v) = g.power_watts {
                all_sensors.push(SensorInfo {
                    identifier: "/gpu/power/total".to_string(),
                    hardware_name: g.name.clone(),
                    hardware_type: "GpuNvidia".to_string(),
                    sensor_name: "GPU Power".to_string(),
                    sensor_type: "Power".to_string(),
                    value: Some(v),
                    unit: "W".to_string(),
                });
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
                    let mp = d.mount_point().to_string_lossy();
                    mp.eq_ignore_ascii_case("C:\\") || mp == "/"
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
        let storage_temp_c = windows_native::read_primary_drive_temp_c();

        if let Some(hw) = hwinfo {
            all_sensors.extend(hw.sensors);
        }

        let peripherals = self
            .peripherals_source
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();

        HardwareSnapshot {
            timestamp: Local::now(),
            cpu_load_percent: cpu_load,
            cpu_temp_c,
            cpu_clock_mhz,
            cpu_power_watts,
            gpu_name: best_gpu.as_ref().map(|g| g.name.clone()),
            gpu_load_percent: best_gpu.as_ref().and_then(|g| g.load_percent),
            gpu_temp_c: best_gpu.as_ref().and_then(|g| g.temp_c),
            gpu_hot_spot_temp_c: None, // Blackwell RTX 50-series does not expose public HotSpot
            gpu_vram_used_mb: best_gpu.as_ref().and_then(|g| g.vram_used_mb),
            gpu_vram_total_mb: best_gpu.as_ref().and_then(|g| g.vram_total_mb),
            gpu_vram_percent: best_gpu.as_ref().and_then(|g| g.vram_percent),
            gpu_power_watts: best_gpu.as_ref().and_then(|g| g.power_watts),
            gpu_fan_rpm: None,
            gpu_fan_percent: best_gpu.as_ref().and_then(|g| g.fan_percent),
            ram_percent,
            ram_used_gb,
            ram_available_gb: ram_avail_gb,
            network_download_bytes_per_sec: net_down,
            network_upload_bytes_per_sec: net_up,
            active_network_interface: active_net,
            storage_temp_c,
            storage_activity_percent: None,
            storage_free_percent,
            active_storage_drive: active_drive,
            motherboard_temp_c,
            primary_fan_rpm,
            battery_percent: windows_native::read_laptop_battery_percent(),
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

fn select_gpu<'a>(
    candidates: &'a [NvidiaGpuReading],
    preferred: Option<&str>,
) -> Option<&'a NvidiaGpuReading> {
    if candidates.is_empty() {
        return None;
    }
    if let Some(pref) = preferred.filter(|s| !s.trim().is_empty())
        && let Some(found) = candidates
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(pref))
    {
        return Some(found);
    }
    candidates.iter().max_by(|a, b| {
        a.vram_total_mb
            .unwrap_or(0.0)
            .total_cmp(&b.vram_total_mb.unwrap_or(0.0))
    })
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
    use crate::pawnio::{decode_amd_rapl_energy_unit, decode_amd_smn_tctl_temp};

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
        let unit = decode_amd_rapl_energy_unit(msr);
        assert!((unit - 1.52587890625e-5).abs() < 1e-12);
    }
}
