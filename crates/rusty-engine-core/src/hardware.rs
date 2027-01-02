use std::collections::HashMap;
use std::sync::Mutex;

use crate::models::{
    AppConfig, HardwareSnapshot, MetricCatalog, MetricType, NetworkSpeedUnit, TemperatureUnit,
};
use crate::peripherals::{DeviceStatus, PeripheralKind, PeripheralState};

#[derive(Debug, Clone)]
pub struct FormattedMetric {
    pub text: String,
    pub numeric_value: Option<f64>,
    pub progress_percent: Option<f64>,
}

impl FormattedMetric {
    pub fn new(text: impl Into<String>, numeric: Option<f64>, progress: Option<f64>) -> Self {
        Self {
            text: text.into(),
            numeric_value: numeric,
            progress_percent: progress,
        }
    }

    pub fn missing() -> Self {
        Self::new("--", None, None)
    }
}

pub struct MetricFormatter;

impl MetricFormatter {
    const MAX_TEMP_C: f64 = 100.0;
    const MAX_HOTSPOT_TEMP_C: f64 = 110.0;
    const MAX_STORAGE_TEMP_C: f64 = 80.0;
    const MAX_MOTHERBOARD_TEMP_C: f64 = 80.0;
    const MAX_CPU_GHZ: f64 = 6.0;
    const MAX_FAN_RPM: f64 = 3000.0;
    const MAX_CPU_WATTS: f64 = 150.0;
    const MAX_GPU_WATTS: f64 = 300.0;

    pub fn resolve(
        snapshot: &HardwareSnapshot,
        metric: MetricType,
        config: &AppConfig,
        custom_sensor_id: Option<&str>,
        decimal_places: u8,
        compact: bool,
    ) -> FormattedMetric {
        let decimals = usize::from(decimal_places.min(2));

        match metric {
            MetricType::None => FormattedMetric::new("", None, None),
            MetricType::CpuLoad => Self::format_percent(snapshot.cpu_load_percent, decimals),
            MetricType::CpuTemp => Self::format_temp(
                snapshot.cpu_temp_c,
                config.temperature_unit,
                decimals,
                Self::MAX_TEMP_C,
            ),
            MetricType::CpuClock => match snapshot.cpu_clock_mhz {
                Some(mhz) => {
                    let ghz = f64::from(mhz) / 1000.0;
                    let text = if compact {
                        format!("{ghz:.1}G")
                    } else {
                        format!("{ghz:.2}GHz")
                    };
                    FormattedMetric::new(
                        text,
                        Some(ghz),
                        Some((ghz / Self::MAX_CPU_GHZ * 100.0).clamp(0.0, 100.0)),
                    )
                }
                None => FormattedMetric::missing(),
            },
            MetricType::CpuPower => Self::format_watts(snapshot.cpu_power_watts, decimals),

            MetricType::GpuLoad => Self::format_percent(snapshot.gpu_load_percent, decimals),
            MetricType::GpuTemp => Self::format_temp(
                snapshot.gpu_temp_c,
                config.temperature_unit,
                decimals,
                Self::MAX_TEMP_C,
            ),
            MetricType::GpuHotSpotTemp => Self::format_temp(
                snapshot.gpu_hot_spot_temp_c,
                config.temperature_unit,
                decimals,
                Self::MAX_HOTSPOT_TEMP_C,
            ),
            MetricType::GpuVramUsed => match snapshot.gpu_vram_used_mb {
                Some(mb) => {
                    let gb = f64::from(mb) / 1024.0;
                    let d = if decimals == 0 { 1 } else { decimals };
                    FormattedMetric::new(
                        format!("{gb:.d$}GB"),
                        Some(gb),
                        snapshot.gpu_vram_percent.map(f64::from),
                    )
                }
                None => FormattedMetric::missing(),
            },
            MetricType::GpuVramPercent => Self::format_percent(snapshot.gpu_vram_percent, decimals),
            MetricType::GpuPower => Self::format_watts(snapshot.gpu_power_watts, decimals),
            MetricType::GpuFanRpm => Self::format_rpm(snapshot.gpu_fan_rpm, compact),
            MetricType::GpuFanPercent => Self::format_percent(snapshot.gpu_fan_percent, decimals),

            MetricType::RamPercent => Self::format_percent(snapshot.ram_percent, decimals),
            MetricType::RamUsedGb => match snapshot.ram_used_gb {
                Some(gb) => {
                    let d = if decimals == 0 { 1 } else { decimals };
                    FormattedMetric::new(
                        format!("{gb:.d$}GB"),
                        Some(f64::from(gb)),
                        snapshot.ram_percent.map(f64::from),
                    )
                }
                None => FormattedMetric::missing(),
            },
            MetricType::RamUsedTotal => match snapshot.ram_used_gb {
                Some(used) => {
                    let total_str = match snapshot.ram_total_gb() {
                        Some(t) => format!("{t:.0}"),
                        None => "?".to_string(),
                    };
                    let text = if compact {
                        format!("{used:.1}/{total_str}G")
                    } else {
                        format!("{used:.1}/{total_str}GB")
                    };
                    FormattedMetric::new(
                        text,
                        Some(f64::from(used)),
                        snapshot.ram_percent.map(f64::from),
                    )
                }
                None => FormattedMetric::missing(),
            },

            MetricType::NetworkDownload => Self::format_network(
                snapshot.network_download_bytes_per_sec,
                config.network_speed_unit,
                compact,
            ),
            MetricType::NetworkUpload => Self::format_network(
                snapshot.network_upload_bytes_per_sec,
                config.network_speed_unit,
                compact,
            ),

            MetricType::StorageTemp => Self::format_temp(
                snapshot.storage_temp_c,
                config.temperature_unit,
                decimals,
                Self::MAX_STORAGE_TEMP_C,
            ),
            MetricType::StorageActivity => {
                Self::format_percent(snapshot.storage_activity_percent, decimals)
            }
            MetricType::StorageFreePercent => {
                Self::format_percent(snapshot.storage_free_percent, decimals)
            }

            MetricType::MotherboardTemp => Self::format_temp(
                snapshot.motherboard_temp_c,
                config.temperature_unit,
                decimals,
                Self::MAX_MOTHERBOARD_TEMP_C,
            ),
            MetricType::FanRpm => Self::format_rpm(snapshot.primary_fan_rpm, compact),

            MetricType::ClockTime => FormattedMetric::new(
                snapshot.timestamp.format("%H:%M:%S").to_string(),
                None,
                None,
            ),
            MetricType::ClockTimeShort => {
                FormattedMetric::new(snapshot.timestamp.format("%H:%M").to_string(), None, None)
            }
            MetricType::ClockDate => FormattedMetric::new(
                snapshot.timestamp.format("%d.%m.%Y").to_string(),
                None,
                None,
            ),
            MetricType::BatteryPercent => Self::format_percent(snapshot.battery_percent, decimals),

            MetricType::HeadsetBattery => Self::format_peripheral_battery(
                snapshot.primary_peripheral_of(&[PeripheralKind::Headset, PeripheralKind::Earbuds]),
                compact,
            ),
            MetricType::MouseBattery => Self::format_peripheral_battery(
                snapshot.primary_peripheral_of(&[PeripheralKind::Mouse]),
                compact,
            ),
            MetricType::MouseDpi => {
                match snapshot
                    .primary_peripheral_of(&[PeripheralKind::Mouse])
                    .and_then(|p| p.dpi.as_ref())
                {
                    Some(dpi) => {
                        let text = if compact {
                            format!("{}", dpi.dpi_x)
                        } else {
                            format!("{}DPI", dpi.dpi_x)
                        };
                        FormattedMetric::new(text, Some(f64::from(dpi.dpi_x)), None)
                    }
                    None => FormattedMetric::missing(),
                }
            }
            MetricType::KeyboardBattery => Self::format_peripheral_battery(
                snapshot.primary_peripheral_of(&[PeripheralKind::Keyboard]),
                compact,
            ),
            MetricType::ControllerBattery => Self::format_peripheral_battery(
                snapshot.primary_peripheral_of(&[PeripheralKind::Controller]),
                compact,
            ),
            MetricType::PeripheralBattery => {
                Self::format_peripheral_battery(snapshot.find_peripheral(custom_sensor_id), compact)
            }

            MetricType::CustomSensor => match snapshot.find_sensor(custom_sensor_id) {
                Some(sensor) => match sensor.value {
                    Some(v) => {
                        let val = f64::from(v);
                        let pct = match sensor.sensor_type.as_str() {
                            "Load" | "Level" | "Control" => Some(val.clamp(0.0, 100.0)),
                            _ => None,
                        };
                        FormattedMetric::new(
                            format!("{val:.decimals$}{}", sensor.unit),
                            Some(val),
                            pct,
                        )
                    }
                    None => FormattedMetric::missing(),
                },
                None => FormattedMetric::missing(),
            },
        }
    }

    /// Metrics that have no reading on this PC now.
    pub fn missing_metrics(snapshot: &HardwareSnapshot, config: &AppConfig) -> Vec<MetricType> {
        let missing = FormattedMetric::missing().text;
        MetricCatalog::ALL
            .iter()
            .map(|m| m.metric_type)
            .filter(|m| !m.needs_source())
            .filter(|m| Self::resolve(snapshot, *m, config, None, 0, false).text == missing)
            .collect()
    }

    pub fn history_key(metric: MetricType, custom_id: Option<&str>) -> String {
        match metric {
            MetricType::CustomSensor => format!("custom:{}", custom_id.unwrap_or("")),
            MetricType::PeripheralBattery => format!("peripheral:{}", custom_id.unwrap_or("")),
            other => format!("{other:?}"),
        }
    }

    pub fn graph_maximum(
        snapshot: &HardwareSnapshot,
        metric: MetricType,
        config: &AppConfig,
        custom_sensor_id: Option<&str>,
    ) -> Option<f64> {
        match metric {
            MetricType::CpuLoad
            | MetricType::GpuLoad
            | MetricType::GpuVramPercent
            | MetricType::GpuFanPercent
            | MetricType::RamPercent
            | MetricType::StorageActivity
            | MetricType::StorageFreePercent
            | MetricType::BatteryPercent
            | MetricType::HeadsetBattery
            | MetricType::MouseBattery
            | MetricType::KeyboardBattery
            | MetricType::ControllerBattery
            | MetricType::PeripheralBattery => Some(100.0),
            MetricType::RamUsedGb | MetricType::RamUsedTotal => {
                snapshot.ram_total_gb().map(f64::from)
            }
            MetricType::GpuVramUsed => snapshot.gpu_vram_total_mb.map(|mb| f64::from(mb) / 1024.0),
            MetricType::CpuTemp | MetricType::GpuTemp => {
                Some(Self::to_unit(Self::MAX_TEMP_C, config.temperature_unit))
            }
            MetricType::GpuHotSpotTemp => Some(Self::to_unit(
                Self::MAX_HOTSPOT_TEMP_C,
                config.temperature_unit,
            )),
            MetricType::StorageTemp => Some(Self::to_unit(
                Self::MAX_STORAGE_TEMP_C,
                config.temperature_unit,
            )),
            MetricType::MotherboardTemp => Some(Self::to_unit(
                Self::MAX_MOTHERBOARD_TEMP_C,
                config.temperature_unit,
            )),
            MetricType::CpuClock => Some(Self::MAX_CPU_GHZ),
            MetricType::CpuPower => Some(Self::MAX_CPU_WATTS),
            MetricType::GpuPower => Some(Self::MAX_GPU_WATTS),
            MetricType::FanRpm | MetricType::GpuFanRpm => Some(Self::MAX_FAN_RPM),
            MetricType::CustomSensor => {
                snapshot
                    .find_sensor(custom_sensor_id)
                    .and_then(|s| match s.sensor_type.as_str() {
                        "Load" | "Level" | "Control" => Some(100.0),
                        "Temperature" => Some(Self::MAX_TEMP_C),
                        "Fan" => Some(Self::MAX_FAN_RPM),
                        _ => None,
                    })
            }
            _ => None,
        }
    }

    fn format_peripheral_battery(
        device: Option<&PeripheralState>,
        _compact: bool,
    ) -> FormattedMetric {
        let Some(dev) = device else {
            return FormattedMetric::missing();
        };

        if dev.status == DeviceStatus::Offline && dev.effective_battery_percent().is_none() {
            return FormattedMetric::new("OFF", None, None);
        }

        match dev.effective_battery_percent() {
            Some(pct) => {
                let p = f64::from(pct.min(100));
                let suffix = if dev.is_charging() { "+" } else { "" };
                FormattedMetric::new(format!("{pct}%{suffix}"), Some(p), Some(p))
            }
            None => FormattedMetric::missing(),
        }
    }

    fn to_unit(temp_c: f64, unit: TemperatureUnit) -> f64 {
        unit.from_celsius(temp_c)
    }

    fn format_percent(value: Option<f32>, decimals: usize) -> FormattedMetric {
        match value {
            Some(v) => {
                let clamped = f64::from(v).clamp(0.0, 100.0);
                FormattedMetric::new(
                    format!("{clamped:.decimals$}%"),
                    Some(clamped),
                    Some(clamped),
                )
            }
            None => FormattedMetric::missing(),
        }
    }

    fn format_temp(
        temp_c: Option<f32>,
        unit: TemperatureUnit,
        decimals: usize,
        max_bar_c: f64,
    ) -> FormattedMetric {
        match temp_c {
            Some(t) if t > 0.1 && t < 250.0 => {
                let val = Self::to_unit(f64::from(t), unit);
                let suffix = match unit {
                    TemperatureUnit::Celsius => "°C",
                    TemperatureUnit::Fahrenheit => "°F",
                };
                let pct = (f64::from(t) / max_bar_c * 100.0).clamp(0.0, 100.0);
                FormattedMetric::new(format!("{val:.decimals$}{suffix}"), Some(val), Some(pct))
            }
            _ => FormattedMetric::missing(),
        }
    }

    fn format_watts(watts: Option<f32>, decimals: usize) -> FormattedMetric {
        match watts {
            Some(w) => {
                let v = f64::from(w);
                FormattedMetric::new(format!("{v:.decimals$}W"), Some(v), None)
            }
            None => FormattedMetric::missing(),
        }
    }

    fn format_rpm(rpm: Option<f32>, compact: bool) -> FormattedMetric {
        match rpm {
            Some(r) => {
                let v = f64::from(r);
                let text = if compact {
                    format!("{v:.0}R")
                } else {
                    format!("{v:.0}RPM")
                };
                FormattedMetric::new(
                    text,
                    Some(v),
                    Some((v / Self::MAX_FAN_RPM * 100.0).clamp(0.0, 100.0)),
                )
            }
            None => FormattedMetric::missing(),
        }
    }

    fn format_network(
        bytes_per_sec: Option<f32>,
        unit: NetworkSpeedUnit,
        compact: bool,
    ) -> FormattedMetric {
        let Some(raw_f) = bytes_per_sec else {
            return FormattedMetric::missing();
        };
        let raw = f64::from(raw_f).max(0.0);

        if unit == NetworkSpeedUnit::BitsPerSecond {
            let bps = raw * 8.0;
            if bps >= 1_000_000.0 {
                let mbps = bps / 1_000_000.0;
                let text = if compact {
                    format!("{mbps:.1}Mb")
                } else {
                    format!("{mbps:.1}Mbps")
                };
                return FormattedMetric::new(text, Some(mbps), None);
            }
            let kbps = bps / 1_000.0;
            let text = if compact {
                format!("{kbps:.0}Kb")
            } else {
                format!("{kbps:.0}Kbps")
            };
            return FormattedMetric::new(text, Some(kbps / 1000.0), None);
        }

        if raw >= 1024.0 * 1024.0 {
            let mb = raw / (1024.0 * 1024.0);
            let text = if compact {
                format!("{mb:.1}M")
            } else {
                format!("{mb:.1}MB/s")
            };
            return FormattedMetric::new(text, Some(mb), None);
        }

        let kb = raw / 1024.0;
        let text = if compact {
            format!("{kb:.0}K")
        } else {
            format!("{kb:.0}KB/s")
        };
        FormattedMetric::new(text, Some(kb / 1024.0), None)
    }
}

/// Filters out Windows virtual/filter network adapter entries that duplicate physical interfaces.
pub struct NetworkAdapterNames;

impl NetworkAdapterNames {
    pub fn select_visible(names: &[String]) -> Vec<String> {
        names
            .iter()
            .filter(|name| {
                !Self::is_hidden_adapter(name) && !Self::is_filter_of_another(name, names)
            })
            .cloned()
            .collect()
    }

    fn is_hidden_adapter(name: &str) -> bool {
        if let Some((_, tail)) = name.rsplit_once("* ") {
            !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit())
        } else {
            false
        }
    }

    fn is_filter_of_another(name: &str, all: &[String]) -> bool {
        let Some((head, tail)) = name.rsplit_once('-') else {
            return false;
        };
        if tail.len() != 4 || !tail.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        all.iter().any(|other| {
            head.len() > other.len()
                && head.starts_with(other.as_str())
                && head.as_bytes().get(other.len()) == Some(&b'-')
        })
    }
}

struct RingBuffer {
    data: Vec<f64>,
    head: usize,
    count: usize,
}

impl RingBuffer {
    fn new(capacity: usize) -> Self {
        Self {
            data: vec![0.0; capacity],
            head: 0,
            count: 0,
        }
    }

    fn push(&mut self, value: f64) {
        self.data[self.head] = value;
        self.head = (self.head + 1) % self.data.len();
        if self.count < self.data.len() {
            self.count += 1;
        }
    }

    fn snapshot(&self) -> Vec<f64> {
        if self.count == 0 {
            return Vec::new();
        }
        let len = self.data.len();
        let start = (self.head + len - self.count) % len;
        let mut out = Vec::with_capacity(self.count);
        for i in 0..self.count {
            out.push(self.data[(start + i) % len]);
        }
        out
    }
}

pub struct MetricHistoryStore {
    capacity: usize,
    buffers: Mutex<HashMap<String, RingBuffer>>,
}

impl MetricHistoryStore {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(8),
            buffers: Mutex::new(HashMap::new()),
        }
    }

    pub fn add_sample(&self, key: &str, value: f64) {
        if !value.is_finite() {
            return;
        }
        if let Ok(mut guard) = self.buffers.lock() {
            guard
                .entry(key.to_string())
                .or_insert_with(|| RingBuffer::new(self.capacity))
                .push(value);
        }
    }

    pub fn get_samples(&self, key: &str) -> Vec<f64> {
        self.buffers
            .lock()
            .ok()
            .and_then(|g| g.get(key).map(RingBuffer::snapshot))
            .unwrap_or_default()
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.buffers.lock() {
            guard.clear();
        }
    }
}
