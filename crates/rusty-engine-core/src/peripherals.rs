use bitflags::bitflags;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

bitflags! {
    /// Capabilities advertised by a peripheral driver.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    pub struct PeripheralCapabilities: u32 {
        const BATTERY       = 0b0000_0001;
        const CHARGING      = 0b0000_0010;
        const SPLIT_BATTERY = 0b0000_0100;
        const DPI           = 0b0000_1000;
        const POLLING_RATE  = 0b0001_0000;
        const CHATMIX       = 0b0010_0000;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PeripheralKind {
    Mouse,
    Headset,
    Earbuds,
    Keyboard,
    Controller,
    Other,
}

impl PeripheralKind {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Mouse => "MSE",
            Self::Headset => "HDS",
            Self::Earbuds => "TWS",
            Self::Keyboard => "KBD",
            Self::Controller => "PAD",
            Self::Other => "DEV",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConnectionKind {
    Dongle24Ghz,
    UsbCable,
    BluetoothClassic,
    BluetoothLe,
    XboxAdapter,
}

impl ConnectionKind {
    pub fn display_label(self) -> &'static str {
        match self {
            Self::Dongle24Ghz => "2.4 GHz",
            Self::UsbCable => "USB",
            Self::BluetoothClassic => "Bluetooth",
            Self::BluetoothLe => "BLE",
            Self::XboxAdapter => "Xbox Wireless",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeviceStatus {
    Online,
    Charging,
    Full,
    Asleep,
    Offline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatteryPart {
    pub label: String,
    pub percent: u8,
    pub is_charging: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatteryState {
    /// Effective percentage shown in UI/OLED/Pill (0..=100). Retained from cache when Asleep.
    pub percent: Option<u8>,
    /// Unmodified raw firmware percentage, when applicable.
    #[serde(default)]
    pub raw_percent: Option<u8>,
    #[serde(default)]
    pub is_charging: bool,
    #[serde(default)]
    pub is_full: bool,
    /// True when the value comes from RAM/disk cache (e.g., mouse asleep or app just launched).
    #[serde(default)]
    pub is_cached: bool,
    /// Optional sub-battery entries for TWS earbuds (L/R/Case) or split ZMK keyboards (L/R).
    #[serde(default)]
    pub parts: Vec<BatteryPart>,
}

impl BatteryState {
    pub fn live(percent: u8, is_charging: bool) -> Self {
        let clamped = percent.min(100);
        Self {
            percent: Some(clamped),
            raw_percent: Some(clamped),
            is_charging,
            is_full: clamped == 100 && !is_charging,
            is_cached: false,
            parts: Vec::new(),
        }
    }

    pub fn effective_percent(&self) -> Option<u8> {
        if let Some(p) = self.percent {
            return Some(p.min(100));
        }
        self.parts.iter().map(|p| p.percent.min(100)).min()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MouseDpiState {
    pub dpi_x: u32,
    #[serde(default)]
    pub dpi_y: Option<u32>,
    #[serde(default)]
    pub stage: Option<u8>,
    #[serde(default)]
    pub polling_rate_hz: Option<u16>,
    /// Unix epoch milliseconds of the last DPI value change (used to flash highlight on the pill).
    #[serde(default)]
    pub changed_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeripheralState {
    pub id: String,
    pub default_name: String,
    pub driver_id: String,
    pub kind: PeripheralKind,
    pub connection: ConnectionKind,
    pub status: DeviceStatus,
    pub capabilities: PeripheralCapabilities,
    #[serde(default)]
    pub battery: Option<BatteryState>,
    #[serde(default)]
    pub dpi: Option<MouseDpiState>,
    pub updated_at: DateTime<Utc>,
}

impl PeripheralState {
    pub fn effective_battery_percent(&self) -> Option<u8> {
        self.battery.as_ref().and_then(|b| b.effective_percent())
    }

    pub fn is_charging(&self) -> bool {
        self.status == DeviceStatus::Charging
            || self.battery.as_ref().is_some_and(|b| b.is_charging)
    }

    pub fn format_compact_dpi(&self) -> Option<String> {
        let dpi = self.dpi.as_ref()?;
        Some(format!("{}", dpi.dpi_x))
    }
}
