use std::fs;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::localization::{AppLanguage, Localizer, ScreenNames};
use crate::models::{
    AppConfig, LayoutTemplate, MetricCatalog, MetricType, ScreenConfig, SparklineStyle,
    WidgetSlotConfig,
};

pub struct ConfigPresets;

impl ConfigPresets {
    pub fn create_default() -> AppConfig {
        AppConfig {
            screens: vec![
                ScreenConfig {
                    id: Uuid::new_v4().simple().to_string(),
                    name: ScreenNames::get(ScreenNames::CPU_GPU),
                    name_key: Some(ScreenNames::CPU_GPU.to_string()),
                    enabled: true,
                    duration_seconds: 5,
                    layout: LayoutTemplate::TwoLines,
                    show_icons: true,
                    show_dividers: true,
                    invert_colors: false,
                    slots: vec![
                        WidgetSlotConfig {
                            primary_metric: MetricType::CpuLoad,
                            secondary_metric: MetricType::CpuTemp,
                            custom_label: Some("CPU".to_string()),
                            show_progress_bar: true,
                            show_icon: true,
                            ..Default::default()
                        },
                        WidgetSlotConfig {
                            primary_metric: MetricType::GpuLoad,
                            secondary_metric: MetricType::GpuTemp,
                            custom_label: Some("GPU".to_string()),
                            show_progress_bar: true,
                            show_icon: true,
                            ..Default::default()
                        },
                    ],
                },
                Self::create_peripherals_screen(),
                ScreenConfig {
                    id: Uuid::new_v4().simple().to_string(),
                    name: ScreenNames::get(ScreenNames::RAM_NETWORK),
                    name_key: Some(ScreenNames::RAM_NETWORK.to_string()),
                    enabled: true,
                    duration_seconds: 4,
                    layout: LayoutTemplate::ThreeLines,
                    show_icons: true,
                    show_dividers: false,
                    invert_colors: false,
                    slots: vec![
                        WidgetSlotConfig {
                            primary_metric: MetricType::RamUsedTotal,
                            secondary_metric: MetricType::RamPercent,
                            custom_label: Some("RAM".to_string()),
                            show_icon: true,
                            ..Default::default()
                        },
                        WidgetSlotConfig {
                            primary_metric: MetricType::NetworkDownload,
                            custom_label: Some("DL".to_string()),
                            show_icon: true,
                            ..Default::default()
                        },
                        WidgetSlotConfig {
                            primary_metric: MetricType::NetworkUpload,
                            custom_label: Some("UL".to_string()),
                            show_icon: true,
                            ..Default::default()
                        },
                    ],
                },
                ScreenConfig {
                    id: Uuid::new_v4().simple().to_string(),
                    name: ScreenNames::get(ScreenNames::CPU_GRAPH),
                    name_key: Some(ScreenNames::CPU_GRAPH.to_string()),
                    enabled: true,
                    duration_seconds: 6,
                    layout: LayoutTemplate::Sparkline,
                    show_icons: true,
                    show_dividers: true,
                    invert_colors: false,
                    slots: vec![WidgetSlotConfig {
                        primary_metric: MetricType::CpuLoad,
                        secondary_metric: MetricType::CpuTemp,
                        custom_label: Some("CPU".to_string()),
                        show_icon: true,
                        sparkline_style: SparklineStyle::FilledArea,
                        ..Default::default()
                    }],
                },
                ScreenConfig {
                    id: Uuid::new_v4().simple().to_string(),
                    name: ScreenNames::get(ScreenNames::CLOCK_DATE),
                    name_key: Some(ScreenNames::CLOCK_DATE.to_string()),
                    enabled: true,
                    duration_seconds: 4,
                    layout: LayoutTemplate::HeroSingle,
                    show_icons: false,
                    show_dividers: true,
                    invert_colors: false,
                    slots: vec![WidgetSlotConfig {
                        primary_metric: MetricType::ClockTime,
                        secondary_metric: MetricType::ClockDate,
                        custom_label: Some(String::new()),
                        show_icon: false,
                        ..Default::default()
                    }],
                },
            ],
            ..Default::default()
        }
    }

    pub fn create_peripherals_screen() -> ScreenConfig {
        ScreenConfig {
            id: Uuid::new_v4().simple().to_string(),
            name: ScreenNames::get(ScreenNames::PERIPHERALS),
            name_key: Some(ScreenNames::PERIPHERALS.to_string()),
            enabled: true,
            duration_seconds: 5,
            layout: LayoutTemplate::TwoLines,
            show_icons: true,
            show_dividers: true,
            invert_colors: false,
            slots: vec![
                WidgetSlotConfig {
                    primary_metric: MetricType::MouseBattery,
                    secondary_metric: MetricType::MouseDpi,
                    custom_label: Some("MSE".to_string()),
                    show_progress_bar: true,
                    show_icon: true,
                    ..Default::default()
                },
                WidgetSlotConfig {
                    primary_metric: MetricType::HeadsetBattery,
                    secondary_metric: MetricType::None,
                    custom_label: Some("HDS".to_string()),
                    show_progress_bar: true,
                    show_icon: true,
                    ..Default::default()
                },
            ],
        }
    }

    pub fn create_minimal_preset_screens() -> Vec<ScreenConfig> {
        vec![ScreenConfig {
            id: Uuid::new_v4().simple().to_string(),
            name: ScreenNames::get(ScreenNames::CPU_GPU_CLASSIC),
            name_key: Some(ScreenNames::CPU_GPU_CLASSIC.to_string()),
            enabled: true,
            duration_seconds: 6,
            layout: LayoutTemplate::TwoLines,
            show_icons: true,
            show_dividers: true,
            invert_colors: false,
            slots: vec![
                WidgetSlotConfig {
                    primary_metric: MetricType::CpuLoad,
                    secondary_metric: MetricType::CpuTemp,
                    custom_label: Some("CPU".to_string()),
                    show_progress_bar: false,
                    show_icon: true,
                    ..Default::default()
                },
                WidgetSlotConfig {
                    primary_metric: MetricType::GpuLoad,
                    secondary_metric: MetricType::GpuTemp,
                    custom_label: Some("GPU".to_string()),
                    show_progress_bar: false,
                    show_icon: true,
                    ..Default::default()
                },
            ],
        }]
    }

    pub fn create_telemetry_grid_preset_screens() -> Vec<ScreenConfig> {
        vec![
            ScreenConfig {
                id: Uuid::new_v4().simple().to_string(),
                name: ScreenNames::get(ScreenNames::GRID_2X2),
                name_key: Some(ScreenNames::GRID_2X2.to_string()),
                enabled: true,
                duration_seconds: 5,
                layout: LayoutTemplate::Grid2x2,
                show_icons: false,
                show_dividers: true,
                invert_colors: false,
                slots: vec![
                    WidgetSlotConfig {
                        primary_metric: MetricType::CpuLoad,
                        custom_label: Some("CPU".to_string()),
                        ..Default::default()
                    },
                    WidgetSlotConfig {
                        primary_metric: MetricType::GpuLoad,
                        custom_label: Some("GPU".to_string()),
                        ..Default::default()
                    },
                    WidgetSlotConfig {
                        primary_metric: MetricType::CpuTemp,
                        custom_label: Some("CT".to_string()),
                        ..Default::default()
                    },
                    WidgetSlotConfig {
                        primary_metric: MetricType::GpuTemp,
                        custom_label: Some("GT".to_string()),
                        ..Default::default()
                    },
                ],
            },
            ScreenConfig {
                id: Uuid::new_v4().simple().to_string(),
                name: ScreenNames::get(ScreenNames::LOAD_BARS),
                name_key: Some(ScreenNames::LOAD_BARS.to_string()),
                enabled: true,
                duration_seconds: 5,
                layout: LayoutTemplate::ProgressBars,
                show_icons: false,
                show_dividers: false,
                invert_colors: false,
                slots: vec![
                    WidgetSlotConfig {
                        primary_metric: MetricType::CpuLoad,
                        custom_label: Some("CPU".to_string()),
                        show_progress_bar: true,
                        ..Default::default()
                    },
                    WidgetSlotConfig {
                        primary_metric: MetricType::GpuLoad,
                        custom_label: Some("GPU".to_string()),
                        show_progress_bar: true,
                        ..Default::default()
                    },
                    WidgetSlotConfig {
                        primary_metric: MetricType::RamPercent,
                        custom_label: Some("RAM".to_string()),
                        show_progress_bar: true,
                        ..Default::default()
                    },
                ],
            },
            ScreenConfig {
                id: Uuid::new_v4().simple().to_string(),
                name: ScreenNames::get(ScreenNames::GPU_GRAPH),
                name_key: Some(ScreenNames::GPU_GRAPH.to_string()),
                enabled: true,
                duration_seconds: 6,
                layout: LayoutTemplate::Sparkline,
                show_icons: true,
                show_dividers: true,
                invert_colors: false,
                slots: vec![WidgetSlotConfig {
                    primary_metric: MetricType::GpuLoad,
                    secondary_metric: MetricType::GpuTemp,
                    custom_label: Some("GPU".to_string()),
                    sparkline_style: SparklineStyle::Bars,
                    ..Default::default()
                }],
            },
        ]
    }
}

pub struct ConfigService {
    config_file_path: PathBuf,
}

impl ConfigService {
    pub fn default_app_data_dir() -> PathBuf {
        if let Ok(appdata) = std::env::var("APPDATA")
            && !appdata.trim().is_empty()
        {
            return PathBuf::from(appdata).join("RustyEngine");
        }
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
            && !xdg.trim().is_empty()
        {
            return PathBuf::from(xdg).join("RustyEngine");
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(".config").join("RustyEngine");
        }
        PathBuf::from("RustyEngine")
    }

    pub fn new(custom_path: Option<PathBuf>) -> Self {
        if let Some(path) = custom_path {
            return Self {
                config_file_path: path,
            };
        }

        let dir = Self::default_app_data_dir();
        let config_file_path = dir.join("config.json");

        // One-time seamless migration from SteelSeriesEngine.ResourceMonitor or legacy SteelSeries.SysMonitor
        if !config_file_path.exists()
            && let Some(parent) = dir.parent()
        {
            for legacy_dir in [
                "SteelSeriesEngine.ResourceMonitor",
                "SteelSeries.SysMonitor",
            ] {
                let legacy_file = parent.join(legacy_dir).join("config.json");
                if legacy_file.exists() {
                    if fs::create_dir_all(&dir).is_ok() {
                        let _ = fs::copy(&legacy_file, &config_file_path);
                    }
                    break;
                }
            }
        }

        Self { config_file_path }
    }

    pub fn config_file_path(&self) -> &Path {
        &self.config_file_path
    }

    pub fn load(&self) -> AppConfig {
        if !self.config_file_path.exists() {
            let defaults = ConfigPresets::create_default();
            let _ = self.save(&defaults);
            return defaults;
        }

        match fs::read_to_string(&self.config_file_path)
            .ok()
            .and_then(|json| serde_json::from_str::<AppConfig>(&json).ok())
        {
            Some(mut loaded) => {
                Self::migrate(&mut loaded);
                Self::normalize(&mut loaded);
                loaded
            }
            None => {
                // Preserve unreadable config so user edits are never silently lost.
                let mut bak = self.config_file_path.clone().into_os_string();
                bak.push(".corrupt.bak");
                let _ = fs::copy(&self.config_file_path, PathBuf::from(bak));
                ConfigPresets::create_default()
            }
        }
    }

    pub fn save(&self, config: &AppConfig) -> std::io::Result<()> {
        let mut normalized = config.clone();
        Self::normalize(&mut normalized);
        if let Some(parent) = self.config_file_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(&normalized)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let mut tmp_os = self.config_file_path.clone().into_os_string();
        tmp_os.push(format!(".tmp.{}", uuid::Uuid::new_v4().simple()));
        let tmp_path = PathBuf::from(tmp_os);
        if let Err(err) = fs::write(&tmp_path, json) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        if let Err(err) = fs::rename(&tmp_path, &self.config_file_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        Ok(())
    }

    pub fn export_to(&self, config: &AppConfig, destination: &Path) -> std::io::Result<()> {
        let mut normalized = config.clone();
        Self::normalize(&mut normalized);
        let json = serde_json::to_string_pretty(&normalized)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        fs::write(destination, json)
    }

    pub fn import_from(&self, source: &Path) -> Result<AppConfig, String> {
        let json = fs::read_to_string(source).map_err(|e| e.to_string())?;
        let mut loaded: AppConfig =
            serde_json::from_str(&json).map_err(|_| Localizer::get("Dialog_InvalidConfig"))?;
        Self::migrate(&mut loaded);
        Self::normalize(&mut loaded);
        Ok(loaded)
    }

    /// Migrates v1 (Polish hardcoded names) and v2 (C# SteelSeriesEngine.ResourceMonitor) configs to v3.
    pub fn migrate(config: &mut AppConfig) {
        if config.config_version < 2 {
            for screen in &mut config.screens {
                if screen.name_key.is_none() {
                    screen.name_key = ScreenNames::find_legacy_key(&screen.name);
                }
            }
        }
    }

    pub fn normalize(config: &mut AppConfig) {
        config.config_version = AppConfig::CURRENT_VERSION;
        config.language = AppLanguage::normalize(config.language.as_deref());
        config.refresh_interval_ms = config.refresh_interval_ms.clamp(250, 5000);
        config.global_screen_duration_seconds = config.global_screen_duration_seconds.clamp(1, 300);
        config.pixel_shift_interval_minutes = config.pixel_shift_interval_minutes.clamp(1, 60);
        config.temperature_alert.cpu_temp_threshold_c = config
            .temperature_alert
            .cpu_temp_threshold_c
            .clamp(40.0, 115.0);
        config.temperature_alert.gpu_temp_threshold_c = config
            .temperature_alert
            .gpu_temp_threshold_c
            .clamp(40.0, 115.0);
        config.battery_alert.default_threshold_percent =
            config.battery_alert.default_threshold_percent.clamp(5, 50);
        config.pill_widget.opacity = config.pill_widget.opacity.clamp(0.35, 1.0);
        config.pill_widget.scale = config.pill_widget.scale.clamp(0.75, 2.0);

        config.presets.retain(|p| !p.name.trim().is_empty());
        config.presets.truncate(AppConfig::MAX_PRESETS);
        for preset in &mut config.presets {
            preset.name = preset.name.trim().to_string();
            preset.settings.presets.clear();
            Self::normalize(&mut preset.settings);
        }
        if let Some(name) = &config.active_preset {
            config.active_preset = config.preset(name).map(|p| p.name.clone());
        }

        if config.screens.is_empty() {
            config.screens = ConfigPresets::create_default().screens;
        }

        for screen in &mut config.screens {
            if screen.id.trim().is_empty() {
                screen.id = Uuid::new_v4().simple().to_string();
            }
            if screen.name.trim().is_empty() {
                screen.name = Localizer::get("Screen_Fallback");
            }
            if let Some(key) = &screen.name_key
                && !ScreenNames::is_built_in(key, &screen.name)
            {
                screen.name_key = None;
            }
            if let Some(key) = &screen.name_key
                && ScreenNames::is_former(key, &screen.name)
            {
                screen.name = ScreenNames::get(key);
            }
            screen.duration_seconds = screen.duration_seconds.clamp(1, 300);
            let required = MetricCatalog::required_slot_count(screen.layout);
            while screen.slots.len() < required {
                screen.slots.push(WidgetSlotConfig::unused());
            }
        }
    }
}
