use std::collections::HashMap;

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::localization::{AppLanguage, Localizer, ScreenNames};
use crate::peripherals::{PeripheralKind, PeripheralState};
use crate::presets::Preset;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum MetricType {
    #[default]
    None,

    // CPU
    CpuLoad,
    CpuTemp,
    CpuClock,
    CpuPower,

    // GPU
    GpuLoad,
    GpuTemp,
    GpuHotSpotTemp,
    GpuVramUsed,
    GpuVramPercent,
    GpuPower,
    GpuFanRpm,
    GpuFanPercent,

    // Memory
    RamPercent,
    RamUsedGb,
    RamUsedTotal,

    // Network
    NetworkDownload,
    NetworkUpload,

    // Storage
    StorageTemp,
    StorageActivity,
    StorageFreePercent,

    // Motherboard / Cooling
    MotherboardTemp,
    FanRpm,

    // System
    ClockTime,
    ClockTimeShort,
    ClockDate,
    BatteryPercent,

    // Wireless Peripherals (HID / Bluetooth / Controllers)
    HeadsetBattery,
    MouseBattery,
    MouseDpi,
    KeyboardBattery,
    ControllerBattery,
    PeripheralBattery,

    // Advanced
    CustomSensor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum LayoutTemplate {
    #[default]
    TwoLines,
    ThreeLines,
    Grid2x2,
    ProgressBars,
    Sparkline,
    HeroSingle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum SparklineStyle {
    #[default]
    FilledArea,
    Line,
    Bars,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[allow(non_camel_case_types)]
pub enum OledDeviceProfile {
    #[default]
    ApexPro_128x40,
    ArctisNovaPro_128x48,
    ArctisPro_128x52,
    Rival700_128x36,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum OledRenderMode {
    #[default]
    Bitmap,
    TextFallback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum TemperatureUnit {
    #[default]
    Celsius,
    Fahrenheit,
}

impl TemperatureUnit {
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Celsius => "°C",
            Self::Fahrenheit => "°F",
        }
    }

    pub fn from_celsius(self, celsius: f64) -> f64 {
        match self {
            Self::Celsius => celsius,
            Self::Fahrenheit => celsius * 9.0 / 5.0 + 32.0,
        }
    }

    pub fn to_celsius(self, value: f64) -> f64 {
        match self {
            Self::Celsius => value,
            Self::Fahrenheit => (value - 32.0) * 5.0 / 9.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum NetworkSpeedUnit {
    #[default]
    BytesPerSecond,
    BitsPerSecond,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum PixelIconType {
    #[default]
    None,
    Cpu,
    Gpu,
    Ram,
    Thermometer,
    NetworkDown,
    NetworkUp,
    Storage,
    Fan,
    Clock,
    Battery,
    Alert,
    Power,
    Headset,
    Mouse,
    Keyboard,
    Controller,
    Charging,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum PillOrientation {
    #[default]
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
/// Theme of the pill and of the app window.
pub enum PillTheme {
    DarkSteel,
    Light,
    #[default]
    AutoWindows,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OledDeviceSpec {
    pub profile: OledDeviceProfile,
    pub display_name: &'static str,
    pub device_type: &'static str,
    pub width: usize,
    pub height: usize,
}

impl OledDeviceSpec {
    pub fn frame_key(self) -> String {
        format!("image-data-{}x{}", self.width, self.height)
    }

    pub const fn byte_length(self) -> usize {
        (self.width * self.height).div_ceil(8)
    }

    pub const fn from_profile(profile: OledDeviceProfile) -> Self {
        match profile {
            OledDeviceProfile::ApexPro_128x40 => Self {
                profile,
                display_name: "Apex Pro / Apex 7 / Apex 5 (128x40)",
                device_type: "screened-128x40",
                width: 128,
                height: 40,
            },
            OledDeviceProfile::ArctisNovaPro_128x48 => Self {
                profile,
                display_name: "Arctis Nova Pro DAC (128x48)",
                device_type: "screened-128x48",
                width: 128,
                height: 48,
            },
            OledDeviceProfile::ArctisPro_128x52 => Self {
                profile,
                display_name: "Arctis Pro Wireless / GameDAC (128x52)",
                device_type: "screened-128x52",
                width: 128,
                height: 52,
            },
            OledDeviceProfile::Rival700_128x36 => Self {
                profile,
                display_name: "Rival 700 / 710 (128x36)",
                device_type: "screened-128x36",
                width: 128,
                height: 36,
            },
        }
    }

    pub const ALL: [Self; 4] = [
        Self::from_profile(OledDeviceProfile::ApexPro_128x40),
        Self::from_profile(OledDeviceProfile::ArctisNovaPro_128x48),
        Self::from_profile(OledDeviceProfile::ArctisPro_128x52),
        Self::from_profile(OledDeviceProfile::Rival700_128x36),
    ];
}

#[derive(Debug, Clone, Copy)]
pub struct MetricDescriptor {
    pub metric_type: MetricType,
    pub category: &'static str,
    pub short_label: &'static str,
    pub icon: PixelIconType,
    pub supports_percentage_bar: bool,
    pub supports_history: bool,
}

impl MetricDescriptor {
    pub fn display_name(self) -> String {
        Localizer::get(&format!("Metric_{:?}", self.metric_type))
    }
}

pub struct MetricCatalog;

impl MetricCatalog {
    pub const ALL: &'static [MetricDescriptor] = &[
        MetricDescriptor {
            metric_type: MetricType::None,
            category: "None",
            short_label: "",
            icon: PixelIconType::None,
            supports_percentage_bar: false,
            supports_history: false,
        },
        // CPU
        MetricDescriptor {
            metric_type: MetricType::CpuLoad,
            category: "CPU",
            short_label: "CPU",
            icon: PixelIconType::Cpu,
            supports_percentage_bar: true,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::CpuTemp,
            category: "CPU",
            short_label: "CPU",
            icon: PixelIconType::Thermometer,
            supports_percentage_bar: true,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::CpuClock,
            category: "CPU",
            short_label: "CLK",
            icon: PixelIconType::Cpu,
            supports_percentage_bar: false,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::CpuPower,
            category: "CPU",
            short_label: "PWR",
            icon: PixelIconType::Power,
            supports_percentage_bar: false,
            supports_history: true,
        },
        // GPU
        MetricDescriptor {
            metric_type: MetricType::GpuLoad,
            category: "GPU",
            short_label: "GPU",
            icon: PixelIconType::Gpu,
            supports_percentage_bar: true,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::GpuTemp,
            category: "GPU",
            short_label: "GPU",
            icon: PixelIconType::Thermometer,
            supports_percentage_bar: true,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::GpuHotSpotTemp,
            category: "GPU",
            short_label: "HOT",
            icon: PixelIconType::Thermometer,
            supports_percentage_bar: true,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::GpuVramUsed,
            category: "GPU",
            short_label: "VRM",
            icon: PixelIconType::Gpu,
            supports_percentage_bar: false,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::GpuVramPercent,
            category: "GPU",
            short_label: "VRM",
            icon: PixelIconType::Gpu,
            supports_percentage_bar: true,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::GpuPower,
            category: "GPU",
            short_label: "GPW",
            icon: PixelIconType::Power,
            supports_percentage_bar: false,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::GpuFanRpm,
            category: "GPU",
            short_label: "FAN",
            icon: PixelIconType::Fan,
            supports_percentage_bar: false,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::GpuFanPercent,
            category: "GPU",
            short_label: "FAN",
            icon: PixelIconType::Fan,
            supports_percentage_bar: true,
            supports_history: true,
        },
        // RAM
        MetricDescriptor {
            metric_type: MetricType::RamPercent,
            category: "Memory",
            short_label: "RAM",
            icon: PixelIconType::Ram,
            supports_percentage_bar: true,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::RamUsedGb,
            category: "Memory",
            short_label: "RAM",
            icon: PixelIconType::Ram,
            supports_percentage_bar: true,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::RamUsedTotal,
            category: "Memory",
            short_label: "RAM",
            icon: PixelIconType::Ram,
            supports_percentage_bar: true,
            supports_history: false,
        },
        // Network
        MetricDescriptor {
            metric_type: MetricType::NetworkDownload,
            category: "Network",
            short_label: "DL",
            icon: PixelIconType::NetworkDown,
            supports_percentage_bar: false,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::NetworkUpload,
            category: "Network",
            short_label: "UL",
            icon: PixelIconType::NetworkUp,
            supports_percentage_bar: false,
            supports_history: true,
        },
        // Storage
        MetricDescriptor {
            metric_type: MetricType::StorageTemp,
            category: "Storage",
            short_label: "SSD",
            icon: PixelIconType::Storage,
            supports_percentage_bar: true,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::StorageActivity,
            category: "Storage",
            short_label: "DSK",
            icon: PixelIconType::Storage,
            supports_percentage_bar: true,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::StorageFreePercent,
            category: "Storage",
            short_label: "FRE",
            icon: PixelIconType::Storage,
            supports_percentage_bar: true,
            supports_history: false,
        },
        // Cooling
        MetricDescriptor {
            metric_type: MetricType::MotherboardTemp,
            category: "Cooling",
            short_label: "MOB",
            icon: PixelIconType::Thermometer,
            supports_percentage_bar: true,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::FanRpm,
            category: "Cooling",
            short_label: "FAN",
            icon: PixelIconType::Fan,
            supports_percentage_bar: false,
            supports_history: true,
        },
        // System
        MetricDescriptor {
            metric_type: MetricType::ClockTime,
            category: "System",
            short_label: "CLK",
            icon: PixelIconType::Clock,
            supports_percentage_bar: false,
            supports_history: false,
        },
        MetricDescriptor {
            metric_type: MetricType::ClockTimeShort,
            category: "System",
            short_label: "CLK",
            icon: PixelIconType::Clock,
            supports_percentage_bar: false,
            supports_history: false,
        },
        MetricDescriptor {
            metric_type: MetricType::ClockDate,
            category: "System",
            short_label: "DAT",
            icon: PixelIconType::Clock,
            supports_percentage_bar: false,
            supports_history: false,
        },
        MetricDescriptor {
            metric_type: MetricType::BatteryPercent,
            category: "System",
            short_label: "BAT",
            icon: PixelIconType::Battery,
            supports_percentage_bar: true,
            supports_history: false,
        },
        // Wireless Peripherals
        MetricDescriptor {
            metric_type: MetricType::HeadsetBattery,
            category: "Peripherals",
            short_label: "HDS",
            icon: PixelIconType::Headset,
            supports_percentage_bar: true,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::MouseBattery,
            category: "Peripherals",
            short_label: "MSE",
            icon: PixelIconType::Mouse,
            supports_percentage_bar: true,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::MouseDpi,
            category: "Peripherals",
            short_label: "DPI",
            icon: PixelIconType::Mouse,
            supports_percentage_bar: false,
            supports_history: false,
        },
        MetricDescriptor {
            metric_type: MetricType::KeyboardBattery,
            category: "Peripherals",
            short_label: "KBD",
            icon: PixelIconType::Keyboard,
            supports_percentage_bar: true,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::ControllerBattery,
            category: "Peripherals",
            short_label: "PAD",
            icon: PixelIconType::Controller,
            supports_percentage_bar: true,
            supports_history: true,
        },
        MetricDescriptor {
            metric_type: MetricType::PeripheralBattery,
            category: "Peripherals",
            short_label: "DEV",
            icon: PixelIconType::Battery,
            supports_percentage_bar: true,
            supports_history: true,
        },
        // Custom
        MetricDescriptor {
            metric_type: MetricType::CustomSensor,
            category: "Advanced",
            short_label: "SNS",
            icon: PixelIconType::Cpu,
            supports_percentage_bar: false,
            supports_history: true,
        },
    ];

    pub fn get(metric: MetricType) -> MetricDescriptor {
        Self::ALL
            .iter()
            .copied()
            .find(|m| m.metric_type == metric)
            .unwrap_or(Self::ALL[0])
    }

    pub fn short_label(metric: MetricType) -> &'static str {
        Self::get(metric).short_label
    }

    pub fn icon(metric: MetricType) -> PixelIconType {
        Self::get(metric).icon
    }

    pub const fn required_slot_count(layout: LayoutTemplate) -> usize {
        match layout {
            LayoutTemplate::TwoLines => 2,
            LayoutTemplate::ThreeLines => 3,
            LayoutTemplate::Grid2x2 => 4,
            LayoutTemplate::ProgressBars => 3,
            LayoutTemplate::Sparkline => 1,
            LayoutTemplate::HeroSingle => 1,
        }
    }

    pub fn layout_display_name(layout: LayoutTemplate) -> String {
        Localizer::get(&format!("Layout_{layout:?}"))
    }
}

fn default_true() -> bool {
    true
}
fn default_config_version() -> u32 {
    1
}
fn default_refresh_ms() -> u32 {
    1000
}
fn default_duration_secs() -> u32 {
    5
}
fn default_pixel_shift_mins() -> u32 {
    3
}
fn default_temp_threshold() -> f64 {
    85.0
}
fn default_battery_threshold() -> u8 {
    15
}
fn default_pill_opacity() -> f32 {
    0.92
}
fn default_pill_scale() -> f32 {
    1.0
}
fn new_screen_id() -> String {
    Uuid::new_v4().simple().to_string()
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    #[serde(default = "default_config_version")]
    pub config_version: u32,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub device_profile: OledDeviceProfile,
    #[serde(default)]
    pub render_mode: OledRenderMode,
    #[serde(default = "default_refresh_ms")]
    pub refresh_interval_ms: u32,
    #[serde(default)]
    pub use_global_screen_duration: bool,
    #[serde(default = "default_duration_secs")]
    pub global_screen_duration_seconds: u32,
    #[serde(default)]
    pub temperature_unit: TemperatureUnit,
    #[serde(default)]
    pub network_speed_unit: NetworkSpeedUnit,
    #[serde(default)]
    pub selected_gpu_name: Option<String>,
    #[serde(default)]
    pub selected_network_interface: Option<String>,
    #[serde(default)]
    pub selected_storage_drive: Option<String>,
    #[serde(default = "default_true")]
    pub enable_pixel_shift: bool,
    #[serde(default = "default_pixel_shift_mins")]
    pub pixel_shift_interval_minutes: u32,
    #[serde(default)]
    pub start_minimized_to_tray: bool,
    #[serde(default = "default_true")]
    pub minimize_to_tray_on_close: bool,
    #[serde(default)]
    pub start_with_windows: bool,
    /// Uses Windows Task Scheduler (`ONLOGON`, `HighestAvailable`) to launch elevated without a UAC prompt.
    #[serde(default)]
    pub start_with_windows_elevated: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub temperature_alert: TemperatureAlertConfig,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub battery_alert: BatteryAlertConfig,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub peripherals: PeripheralsConfig,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub pill_widget: PillWidgetConfig,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub updater: UpdaterConfig,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub screens: Vec<ScreenConfig>,
    /// The editor keeps the edited screen on the keyboard.
    #[serde(default = "default_true")]
    pub pin_edited_screen: bool,
    #[serde(default)]
    pub app_theme: PillTheme,
    /// Saved by the user, see `presets.rs`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub presets: Vec<Preset>,
    /// Name of the preset chosen or saved last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_preset: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdaterConfig {
    #[serde(default = "default_true")]
    pub auto_check_enabled: bool,
    #[serde(default)]
    pub include_prereleases: bool,
    #[serde(default)]
    pub skipped_version: Option<String>,
    #[serde(default)]
    pub last_etag: Option<String>,
    #[serde(default)]
    pub last_checked_utc: Option<String>,
}

impl Default for UpdaterConfig {
    fn default() -> Self {
        Self {
            auto_check_enabled: true,
            include_prereleases: false,
            skipped_version: None,
            last_etag: None,
            last_checked_utc: None,
        }
    }
}

impl AppConfig {
    /// Version 3 adds `battery_alert`, `peripherals`, and `pill_widget` for RustyEngine.
    pub const CURRENT_VERSION: u32 = 3;
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            config_version: Self::CURRENT_VERSION,
            language: None,
            device_profile: OledDeviceProfile::ApexPro_128x40,
            render_mode: OledRenderMode::Bitmap,
            refresh_interval_ms: 1000,
            use_global_screen_duration: false,
            global_screen_duration_seconds: 5,
            temperature_unit: TemperatureUnit::Celsius,
            network_speed_unit: NetworkSpeedUnit::BytesPerSecond,
            selected_gpu_name: None,
            selected_network_interface: None,
            selected_storage_drive: None,
            enable_pixel_shift: true,
            pixel_shift_interval_minutes: 3,
            start_minimized_to_tray: false,
            minimize_to_tray_on_close: true,
            start_with_windows: false,
            start_with_windows_elevated: false,
            temperature_alert: TemperatureAlertConfig::default(),
            battery_alert: BatteryAlertConfig::default(),
            peripherals: PeripheralsConfig::default(),
            pill_widget: PillWidgetConfig::default(),
            updater: UpdaterConfig::default(),
            screens: Vec::new(),
            pin_edited_screen: true,
            app_theme: PillTheme::AutoWindows,
            presets: Vec::new(),
            active_preset: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenConfig {
    #[serde(default = "new_screen_id")]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_key: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_duration_secs")]
    pub duration_seconds: u32,
    #[serde(default)]
    pub layout: LayoutTemplate,
    #[serde(default = "default_true")]
    pub show_icons: bool,
    #[serde(default = "default_true")]
    pub show_dividers: bool,
    #[serde(default)]
    pub invert_colors: bool,
    #[serde(default)]
    pub slots: Vec<WidgetSlotConfig>,
}

impl ScreenConfig {
    pub fn duplicate(&self) -> Self {
        Self {
            id: new_screen_id(),
            name: Localizer::format("Screen_Copy", &[&self.name]),
            name_key: None,
            enabled: self.enabled,
            duration_seconds: self.duration_seconds,
            layout: self.layout,
            show_icons: self.show_icons,
            show_dividers: self.show_dividers,
            invert_colors: self.invert_colors,
            slots: self.slots.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetSlotConfig {
    /// A field that is off keeps its settings but is not drawn.
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub primary_metric: MetricType,
    #[serde(default)]
    pub secondary_metric: MetricType,
    #[serde(default)]
    pub custom_label: Option<String>,
    #[serde(default)]
    pub custom_sensor_id: Option<String>,
    #[serde(default)]
    pub show_progress_bar: bool,
    #[serde(default = "default_true")]
    pub show_icon: bool,
    #[serde(default)]
    pub decimal_places: u8,
    #[serde(default)]
    pub sparkline_style: SparklineStyle,
}

impl Default for WidgetSlotConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            primary_metric: MetricType::CpuLoad,
            secondary_metric: MetricType::None,
            custom_label: None,
            custom_sensor_id: None,
            show_progress_bar: false,
            show_icon: true,
            decimal_places: 0,
            sparkline_style: SparklineStyle::FilledArea,
        }
    }
}

impl WidgetSlotConfig {
    /// A field added only because the layout has room for it: off until the user needs it.
    pub fn unused() -> Self {
        Self {
            enabled: false,
            primary_metric: MetricType::None,
            ..Default::default()
        }
    }

    /// Whether the option to show a progress bar changes anything.
    pub fn can_choose_bar(&self, layout: LayoutTemplate) -> bool {
        matches!(
            layout,
            LayoutTemplate::TwoLines | LayoutTemplate::HeroSingle
        ) && self.primary_metric.has_percentage()
    }

    /// Whether the second metric is drawn. In the large layout a progress bar takes its place.
    pub fn shows_secondary(&self, layout: LayoutTemplate) -> bool {
        match layout {
            LayoutTemplate::TwoLines | LayoutTemplate::ThreeLines | LayoutTemplate::Sparkline => {
                true
            }
            LayoutTemplate::HeroSingle => !(self.show_progress_bar && self.can_choose_bar(layout)),
            LayoutTemplate::Grid2x2 | LayoutTemplate::ProgressBars => false,
        }
    }

    pub fn visible_secondary(&self, layout: LayoutTemplate) -> MetricType {
        if self.shows_secondary(layout)
            && self.primary_metric.goes_with(self.secondary_metric, layout)
        {
            self.secondary_metric
        } else {
            MetricType::None
        }
    }

    /// Changes the metric. A standard label such as "DL" belongs to the previous one and goes.
    pub fn set_primary_metric(&mut self, metric: MetricType) {
        self.primary_metric = metric;
        let is_standard = self.custom_label.as_deref().is_some_and(|label| {
            let label = label.trim();
            ["CT", "GT"].contains(&label)
                || MetricCatalog::ALL.iter().any(|m| m.short_label == label)
        });
        if is_standard {
            self.custom_label = None;
        }
        if metric.needs_source() && self.secondary_metric.needs_source() {
            self.secondary_metric = MetricType::None;
        }
    }

    pub fn is_active(&self) -> bool {
        self.enabled && self.primary_metric != MetricType::None
    }

    pub fn effective_label(&self) -> String {
        match &self.custom_label {
            Some(lbl) if !lbl.trim().is_empty() => lbl.trim().to_string(),
            _ => MetricCatalog::short_label(self.primary_metric).to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TemperatureAlertConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_temp_threshold")]
    pub cpu_temp_threshold_c: f64,
    #[serde(default = "default_temp_threshold")]
    pub gpu_temp_threshold_c: f64,
    #[serde(default = "default_true")]
    pub flash_invert: bool,
    #[serde(default = "default_true")]
    pub override_active_screen: bool,
}

impl Default for TemperatureAlertConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            cpu_temp_threshold_c: 85.0,
            gpu_temp_threshold_c: 85.0,
            flash_invert: true,
            override_active_screen: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatteryAlertConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_battery_threshold")]
    pub default_threshold_percent: u8,
    #[serde(default)]
    pub per_device_thresholds: HashMap<String, u8>,
}

impl Default for BatteryAlertConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            default_threshold_percent: 15,
            per_device_thresholds: HashMap::new(),
        }
    }
}

impl BatteryAlertConfig {
    pub fn threshold_for(&self, device_id: &str) -> u8 {
        self.per_device_thresholds
            .get(device_id)
            .copied()
            .unwrap_or(self.default_threshold_percent)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeripheralsConfig {
    /// Master switch for everything that deals with wireless devices.
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub enable_hid_24ghz: bool,
    #[serde(default = "default_true")]
    pub enable_bluetooth: bool,
    #[serde(default = "default_true")]
    pub enable_controllers: bool,
    /// When true, applies Li-ion voltage discharge curve correction to Incott PixArt raw percentage.
    #[serde(default)]
    pub incott_li_ion_curve: bool,
    /// When true, keeps cached headset battery when headset powers off instead of showing OFF.
    #[serde(default)]
    pub keep_cached_when_headset_off: bool,
    /// User-defined short aliases per stable peripheral ID.
    #[serde(default)]
    pub device_aliases: HashMap<String, String>,
    /// Peripheral IDs hidden from pill widget & tray tooltip.
    #[serde(default)]
    pub hidden_devices: Vec<String>,
}

impl Default for PeripheralsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            enable_hid_24ghz: true,
            enable_bluetooth: true,
            enable_controllers: true,
            incott_li_ion_curve: false,
            keep_cached_when_headset_off: false,
            device_aliases: HashMap::new(),
            hidden_devices: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PillWidgetConfig {
    /// Off by default: the pill is useful only with wireless peripherals.
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub always_on_top: bool,
    #[serde(default)]
    pub lock_position: bool,
    #[serde(default)]
    pub click_through: bool,
    #[serde(default = "default_true")]
    pub show_dpi: bool,
    #[serde(default)]
    pub show_polling_rate: bool,
    #[serde(default = "default_true")]
    pub hide_offline: bool,
    #[serde(default = "default_true")]
    pub dim_asleep: bool,
    #[serde(default = "default_true")]
    pub flash_on_dpi_change: bool,
    #[serde(default = "default_pill_opacity")]
    pub opacity: f32,
    #[serde(default = "default_pill_scale")]
    pub scale: f32,
    #[serde(default)]
    pub orientation: PillOrientation,
    #[serde(default)]
    pub theme: PillTheme,
    #[serde(default)]
    pub pos_x: Option<i32>,
    #[serde(default)]
    pub pos_y: Option<i32>,
    /// Explicit ordering of peripheral IDs on the floating pill.
    #[serde(default)]
    pub device_order: Vec<String>,
}

impl Default for PillWidgetConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            always_on_top: true,
            lock_position: false,
            click_through: false,
            show_dpi: true,
            show_polling_rate: false,
            hide_offline: true,
            dim_asleep: true,
            flash_on_dpi_change: true,
            opacity: 0.92,
            scale: 1.0,
            orientation: PillOrientation::Horizontal,
            theme: PillTheme::AutoWindows,
            pos_x: None,
            pos_y: None,
            device_order: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SensorInfo {
    pub identifier: String,
    pub hardware_name: String,
    pub hardware_type: String,
    pub sensor_name: String,
    pub sensor_type: String,
    pub value: Option<f32>,
    pub unit: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlertKind {
    #[default]
    None,
    CpuAndGpu,
    Cpu,
    Gpu,
    LowBattery,
    Test,
}

impl AlertKind {
    /// Heading of the alert screen in the language of the app.
    pub fn title(self) -> String {
        self.title_in(Localizer::current_language())
    }

    pub fn title_in(self, lang: AppLanguage) -> String {
        match self {
            Self::None => String::new(),
            _ => Localizer::get_in(&format!("Oled_Alert{self:?}"), lang),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AlertStatus {
    pub is_active: bool,
    pub title: String,
    pub detail: String,
    pub current_temp_c: f64,
    pub threshold_c: f64,
    pub kind: AlertKind,
}

#[derive(Debug, Clone)]
pub struct HardwareSnapshot {
    pub timestamp: DateTime<Local>,

    // CPU
    pub cpu_load_percent: Option<f32>,
    pub cpu_temp_c: Option<f32>,
    pub cpu_clock_mhz: Option<f32>,
    pub cpu_power_watts: Option<f32>,

    // GPU
    pub gpu_name: Option<String>,
    pub gpu_load_percent: Option<f32>,
    pub gpu_temp_c: Option<f32>,
    pub gpu_hot_spot_temp_c: Option<f32>,
    pub gpu_vram_used_mb: Option<f32>,
    pub gpu_vram_total_mb: Option<f32>,
    pub gpu_vram_percent: Option<f32>,
    pub gpu_power_watts: Option<f32>,
    pub gpu_fan_rpm: Option<f32>,
    pub gpu_fan_percent: Option<f32>,

    // RAM
    pub ram_percent: Option<f32>,
    pub ram_used_gb: Option<f32>,
    pub ram_available_gb: Option<f32>,

    // Network (bytes/sec)
    pub network_download_bytes_per_sec: Option<f32>,
    pub network_upload_bytes_per_sec: Option<f32>,
    pub active_network_interface: Option<String>,

    // Storage
    pub storage_temp_c: Option<f32>,
    pub storage_activity_percent: Option<f32>,
    pub storage_free_percent: Option<f32>,
    pub active_storage_drive: Option<String>,

    // Motherboard / Fans
    pub motherboard_temp_c: Option<f32>,
    pub primary_fan_rpm: Option<f32>,

    // Laptop battery
    pub battery_percent: Option<f32>,
    /// A portable PC with a battery. A desktop PC with a UPS is not one.
    pub is_laptop: bool,

    // Wireless Peripherals (headsets, mice, keyboards, controllers, Bluetooth)
    pub peripherals: Vec<PeripheralState>,

    // Full catalog
    pub all_sensors: Vec<SensorInfo>,
    pub gpu_devices: Vec<String>,
    pub network_interfaces: Vec<String>,
    pub storage_drives: Vec<String>,
}

impl Default for HardwareSnapshot {
    fn default() -> Self {
        Self {
            timestamp: Local::now(),
            cpu_load_percent: None,
            cpu_temp_c: None,
            cpu_clock_mhz: None,
            cpu_power_watts: None,
            gpu_name: None,
            gpu_load_percent: None,
            gpu_temp_c: None,
            gpu_hot_spot_temp_c: None,
            gpu_vram_used_mb: None,
            gpu_vram_total_mb: None,
            gpu_vram_percent: None,
            gpu_power_watts: None,
            gpu_fan_rpm: None,
            gpu_fan_percent: None,
            ram_percent: None,
            ram_used_gb: None,
            ram_available_gb: None,
            network_download_bytes_per_sec: None,
            network_upload_bytes_per_sec: None,
            active_network_interface: None,
            storage_temp_c: None,
            storage_activity_percent: None,
            storage_free_percent: None,
            active_storage_drive: None,
            motherboard_temp_c: None,
            primary_fan_rpm: None,
            battery_percent: None,
            is_laptop: false,
            peripherals: Vec::new(),
            all_sensors: Vec::new(),
            gpu_devices: Vec::new(),
            network_interfaces: Vec::new(),
            storage_drives: Vec::new(),
        }
    }
}

impl HardwareSnapshot {
    pub fn ram_total_gb(&self) -> Option<f32> {
        Some(self.ram_used_gb? + self.ram_available_gb?)
    }

    pub fn find_sensor(&self, identifier: Option<&str>) -> Option<&SensorInfo> {
        let id = identifier?.trim();
        if id.is_empty() {
            return None;
        }
        self.all_sensors
            .iter()
            .find(|s| s.identifier.eq_ignore_ascii_case(id))
    }

    pub fn find_peripheral(&self, id: Option<&str>) -> Option<&PeripheralState> {
        let target = id?.trim();
        if target.is_empty() {
            return None;
        }
        self.peripherals
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(target))
    }

    pub fn primary_peripheral_of(&self, kinds: &[PeripheralKind]) -> Option<&PeripheralState> {
        // Prefer an online/charging/asleep device with a known battery or DPI over an offline one.
        self.peripherals
            .iter()
            .filter(|p| kinds.contains(&p.kind))
            .max_by_key(|p| {
                let has_reading = p.effective_battery_percent().is_some() || p.dpi.is_some();
                let status_rank = match p.status {
                    crate::peripherals::DeviceStatus::Online => 4,
                    crate::peripherals::DeviceStatus::Charging => 4,
                    crate::peripherals::DeviceStatus::Full => 3,
                    crate::peripherals::DeviceStatus::Asleep => 2,
                    crate::peripherals::DeviceStatus::Offline => 1,
                };
                (has_reading as u8, status_rank)
            })
    }

    pub fn evaluate_temperature_alert(&self, cfg: &TemperatureAlertConfig) -> AlertStatus {
        if !cfg.enabled {
            return AlertStatus::default();
        }

        let cpu_hot = self
            .cpu_temp_c
            .is_some_and(|t| f64::from(t) >= cfg.cpu_temp_threshold_c);
        let gpu_hot = self
            .gpu_temp_c
            .is_some_and(|t| f64::from(t) >= cfg.gpu_temp_threshold_c);

        if cpu_hot && gpu_hot {
            let cpu = self.cpu_temp_c.unwrap_or(0.0);
            let gpu = self.gpu_temp_c.unwrap_or(0.0);
            return AlertStatus {
                is_active: true,
                title: AlertKind::CpuAndGpu.title(),
                detail: format!("CPU {cpu:.0}C  GPU {gpu:.0}C"),
                current_temp_c: f64::from(cpu.max(gpu)),
                threshold_c: cfg.cpu_temp_threshold_c.min(cfg.gpu_temp_threshold_c),
                kind: AlertKind::CpuAndGpu,
            };
        }

        if cpu_hot {
            let cpu = self.cpu_temp_c.unwrap_or(0.0);
            return AlertStatus {
                is_active: true,
                title: AlertKind::Cpu.title(),
                detail: format!("CPU {cpu:.0}C (>{:.0}C)", cfg.cpu_temp_threshold_c),
                current_temp_c: f64::from(cpu),
                threshold_c: cfg.cpu_temp_threshold_c,
                kind: AlertKind::Cpu,
            };
        }

        if gpu_hot {
            let gpu = self.gpu_temp_c.unwrap_or(0.0);
            return AlertStatus {
                is_active: true,
                title: AlertKind::Gpu.title(),
                detail: format!("GPU {gpu:.0}C (>{:.0}C)", cfg.gpu_temp_threshold_c),
                current_temp_c: f64::from(gpu),
                threshold_c: cfg.gpu_temp_threshold_c,
                kind: AlertKind::Gpu,
            };
        }

        AlertStatus::default()
    }

    pub fn evaluate_battery_alert(&self, cfg: &BatteryAlertConfig) -> AlertStatus {
        if !cfg.enabled {
            return AlertStatus::default();
        }
        let mut lowest: Option<(&PeripheralState, u8, u8)> = None;
        for dev in &self.peripherals {
            if dev.status == crate::peripherals::DeviceStatus::Offline || dev.is_charging() {
                continue;
            }
            let Some(pct) = dev.effective_battery_percent() else {
                continue;
            };
            let thr = cfg.threshold_for(&dev.id);
            if pct <= thr && lowest.is_none_or(|(_, lp, _)| pct < lp) {
                lowest = Some((dev, pct, thr));
            }
        }
        if let Some((dev, pct, thr)) = lowest {
            return AlertStatus {
                is_active: true,
                title: AlertKind::LowBattery.title(),
                detail: format!("{} {pct}% (<={thr}%)", dev.kind.short_label()),
                current_temp_c: f64::from(pct),
                threshold_c: f64::from(thr),
                kind: AlertKind::LowBattery,
            };
        }
        AlertStatus::default()
    }
}

impl MetricType {
    /// Whether the value can fill a progress bar. A custom sensor can only if it is a load.
    pub fn has_percentage(self) -> bool {
        !matches!(
            self,
            Self::None
                | Self::CpuPower
                | Self::GpuPower
                | Self::NetworkDownload
                | Self::NetworkUpload
                | Self::MouseDpi
        ) && !self.is_clock()
    }

    pub fn is_clock(self) -> bool {
        matches!(
            self,
            Self::ClockTime | Self::ClockTimeShort | Self::ClockDate
        )
    }

    /// The fewest and the most decimals that change how the value looks.
    pub fn decimals(self) -> Option<std::ops::RangeInclusive<u8>> {
        match self {
            Self::GpuVramUsed | Self::RamUsedGb => Some(1..=2),
            Self::None
            | Self::CpuClock
            | Self::GpuFanRpm
            | Self::FanRpm
            | Self::RamUsedTotal
            | Self::NetworkDownload
            | Self::NetworkUpload => None,
            m if m.is_clock() || m.is_peripheral() => None,
            _ => Some(0..=2),
        }
    }

    /// Whether `second` makes sense next to this metric. The time and the date go together, but
    /// not with a reading. In the large layout the second metric has a line of its own.
    pub fn goes_with(self, second: Self, layout: LayoutTemplate) -> bool {
        let both_clocks = self.is_clock() && second.is_clock();
        if second == Self::None {
            true
        } else if self == second || (self.needs_source() && second.needs_source()) {
            false
        } else if both_clocks {
            (self == Self::ClockDate) != (second == Self::ClockDate)
        } else {
            layout == LayoutTemplate::HeroSingle || self.is_clock() == second.is_clock()
        }
    }

    /// Whether `custom_sensor_id` says what to show.
    pub fn needs_source(self) -> bool {
        matches!(self, Self::CustomSensor | Self::PeripheralBattery)
    }

    /// Battery or DPI of a wireless device.
    pub fn is_peripheral(self) -> bool {
        matches!(
            self,
            Self::MouseBattery
                | Self::HeadsetBattery
                | Self::KeyboardBattery
                | Self::ControllerBattery
                | Self::PeripheralBattery
                | Self::MouseDpi
        )
    }
}

impl LayoutTemplate {
    /// The graph has a frame of its own instead.
    pub fn has_dividers(self) -> bool {
        self != Self::Sparkline
    }

    pub fn has_icons(self) -> bool {
        !matches!(self, Self::Grid2x2 | Self::HeroSingle)
    }

    /// Letters of a label that fit next to the value.
    pub fn label_chars(self) -> usize {
        match self {
            Self::Grid2x2 => 3,
            Self::ProgressBars => 4,
            _ => 12,
        }
    }
}

impl ScreenConfig {
    /// Whether the screen shows nothing but wireless devices.
    pub fn is_peripherals_only(&self) -> bool {
        let used = MetricCatalog::required_slot_count(self.layout);
        let mut metrics = self
            .slots
            .iter()
            .take(used)
            .filter(|s| s.is_active())
            .flat_map(|s| [s.primary_metric, s.visible_secondary(self.layout)])
            .filter(|m| *m != MetricType::None)
            .peekable();
        metrics.peek().is_some() && metrics.all(MetricType::is_peripheral)
    }

    /// The screen as it looks while wireless devices are turned off: their metrics give their
    /// place to the others. A screen with nothing else stays as it is, see `is_in_rotation`.
    pub fn without_peripherals(mut self) -> Self {
        if self.is_peripherals_only() {
            return self;
        }
        let layout = self.layout;
        for slot in &mut self.slots {
            let secondary = slot.visible_secondary(layout);
            if secondary.is_peripheral() {
                slot.secondary_metric = MetricType::None;
            }
            if slot.primary_metric.is_peripheral() {
                if secondary == MetricType::None || secondary.is_peripheral() {
                    slot.enabled = false;
                } else {
                    slot.set_primary_metric(secondary);
                    slot.secondary_metric = MetricType::None;
                }
            }
        }
        self
    }
}

impl AppConfig {
    /// Screens of wireless devices would only show dashes while those are turned off.
    pub fn is_in_rotation(&self, screen: &ScreenConfig) -> bool {
        screen.enabled && (self.peripherals.enabled || !screen.is_peripherals_only())
    }
}

pub fn localize_screen_names(config: &mut AppConfig) {
    for screen in &mut config.screens {
        if let Some(key) = &screen.name_key {
            screen.name = ScreenNames::get(key);
        }
    }
}
