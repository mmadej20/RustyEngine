use std::time::Duration;

use chrono::Utc;
use rusty_engine_core::peripherals::{
    BatteryState, ConnectionKind, DeviceStatus, PeripheralCapabilities, PeripheralKind,
    PeripheralState,
};

use crate::hid_transport::{HidDeviceInfo, HidTransport};

pub const VENDOR_SONY: u16 = 0x054C;
pub const PID_DUALSENSE: u16 = 0x0CE6;
pub const PID_DUALSENSE_EDGE: u16 = 0x0DF2;
pub const PID_DUALSHOCK4_V1: u16 = 0x05C4;
pub const PID_DUALSHOCK4_V2: u16 = 0x09CC;

pub const VENDOR_NINTENDO: u16 = 0x057E;
pub const PID_SWITCH_PRO: u16 = 0x2009;
pub const PID_JOYCON_L: u16 = 0x2006;
pub const PID_JOYCON_R: u16 = 0x2007;

/// Decodes a Sony DualSense / DualSense Edge HID input report (USB 0x01 or Bluetooth 0x31).
pub fn parse_dualsense_report(report: &[u8]) -> Option<(u8, bool)> {
    let status_byte = match report.first().copied()? {
        0x01 if report.len() > 53 => report[53],
        0x31 if report.len() > 54 => report[54],
        _ => return None,
    };
    let level_nibble = status_byte & 0x0F;
    let power_state = (status_byte >> 4) & 0x0F;
    let charging = power_state == 0x01;
    let percent = if power_state == 0x02 {
        100
    } else {
        (level_nibble.min(10) * 10 + 5).min(100)
    };
    Some((percent, charging))
}

/// Decodes a Sony DualShock 4 HID input report (USB 0x01 or Bluetooth 0x11).
pub fn parse_dualshock4_report(report: &[u8]) -> Option<(u8, bool)> {
    let byte = match report.first().copied()? {
        0x01 if report.len() > 30 => report[30],
        0x11 if report.len() > 32 => report[32],
        _ => return None,
    };
    let cable = (byte & 0x10) != 0;
    let level = byte & 0x0F;
    let (percent, charging) = if cable {
        if level >= 11 {
            (100, false)
        } else {
            ((level.min(10) * 10), true)
        }
    } else {
        ((level.min(10) * 10).max(5), false)
    };
    Some((percent, charging))
}

/// Decodes Nintendo Switch Pro Controller / Joy-Con standard full input report (0x30).
/// Byte 2 upper nibble: bit 4 = charging, bits 5..7 = level (0=empty, 2=critical, 4=low, 6=medium, 8=full).
pub fn parse_switch_report(report: &[u8]) -> Option<(u8, bool)> {
    if report.len() < 3 || report[0] != 0x30 {
        return None;
    }
    let nibble = (report[2] >> 4) & 0x0F;
    let charging = (nibble & 0x01) != 0;
    let level = nibble & 0x0E;
    let percent = match level {
        8.. => 100,
        6 => 75,
        4 => 50,
        2 => 25,
        _ => 10,
    };
    Some((percent, charging))
}

pub fn poll_hid_controllers(
    transport: &dyn HidTransport,
    devices: &[HidDeviceInfo],
) -> Vec<PeripheralState> {
    let mut out = Vec::new();
    let mut seen = Vec::new();

    for dev in devices {
        let key = (dev.vendor_id, dev.product_id);
        if seen.contains(&key) {
            continue;
        }

        let Some((name, is_ds, is_ds4, is_switch)) = (match key {
            (VENDOR_SONY, PID_DUALSENSE) => Some(("Sony DualSense", true, false, false)),
            (VENDOR_SONY, PID_DUALSENSE_EDGE) => Some(("Sony DualSense Edge", true, false, false)),
            (VENDOR_SONY, PID_DUALSHOCK4_V1 | PID_DUALSHOCK4_V2) => {
                Some(("Sony DualShock 4", false, true, false))
            }
            (VENDOR_NINTENDO, PID_SWITCH_PRO) => Some(("Nintendo Switch Pro", false, false, true)),
            (VENDOR_NINTENDO, PID_JOYCON_L) => Some(("Nintendo Joy-Con (L)", false, false, true)),
            (VENDOR_NINTENDO, PID_JOYCON_R) => Some(("Nintendo Joy-Con (R)", false, false, true)),
            _ => None,
        }) else {
            continue;
        };

        let Ok(mut handle) = transport.open(&dev.path, true) else {
            continue;
        };
        let mut buf = vec![0u8; dev.input_report_len.max(78)];
        let Ok(n) = handle.read_input(&mut buf, Duration::from_millis(80)) else {
            continue;
        };

        let parsed = if is_ds {
            parse_dualsense_report(&buf[..n])
        } else if is_ds4 {
            parse_dualshock4_report(&buf[..n])
        } else if is_switch {
            parse_switch_report(&buf[..n])
        } else {
            None
        };

        if let Some((percent, charging)) = parsed {
            seen.push(key);
            let path_lower = dev.path.to_ascii_lowercase();
            let is_bt = if is_switch {
                path_lower.contains("bth") || path_lower.contains("00001124")
            } else {
                matches!(buf.first().copied(), Some(0x31 | 0x11)) || path_lower.contains("bth")
            };
            let status = if charging {
                DeviceStatus::Charging
            } else if percent == 100 {
                DeviceStatus::Full
            } else {
                DeviceStatus::Online
            };

            out.push(PeripheralState {
                id: format!("controller:{:04x}:{:04x}", dev.vendor_id, dev.product_id),
                default_name: name.to_string(),
                driver_id: "hid-controller".to_string(),
                kind: PeripheralKind::Controller,
                connection: if is_bt {
                    ConnectionKind::BluetoothClassic
                } else {
                    ConnectionKind::UsbCable
                },
                status,
                capabilities: PeripheralCapabilities::BATTERY | PeripheralCapabilities::CHARGING,
                battery: Some(BatteryState::live(percent, charging)),
                dpi: None,
                updated_at: Utc::now(),
            });
        }
    }

    out
}

/// Polls Xbox controllers via Windows XInput (`XInputGetBatteryInformation`).
#[cfg(windows)]
pub fn poll_xinput_controllers() -> Vec<PeripheralState> {
    use windows::Win32::UI::Input::XboxController::{
        BATTERY_DEVTYPE_GAMEPAD, BATTERY_LEVEL_EMPTY, BATTERY_LEVEL_FULL, BATTERY_LEVEL_LOW,
        BATTERY_LEVEL_MEDIUM, BATTERY_TYPE_DISCONNECTED, BATTERY_TYPE_WIRED,
        XINPUT_BATTERY_INFORMATION, XInputGetBatteryInformation,
    };

    let mut out = Vec::new();
    for slot in 0..4u32 {
        let mut info = XINPUT_BATTERY_INFORMATION::default();
        let rc = unsafe { XInputGetBatteryInformation(slot, BATTERY_DEVTYPE_GAMEPAD, &mut info) };
        if rc != 0 || info.BatteryType == BATTERY_TYPE_DISCONNECTED {
            continue;
        }
        let wired = info.BatteryType == BATTERY_TYPE_WIRED;
        let percent = match info.BatteryLevel {
            BATTERY_LEVEL_FULL => 100,
            BATTERY_LEVEL_MEDIUM => 70,
            BATTERY_LEVEL_LOW => 30,
            BATTERY_LEVEL_EMPTY => 10,
            _ => continue,
        };
        out.push(PeripheralState {
            id: format!("xinput:pad:{slot}"),
            default_name: if slot == 0 {
                "Xbox Controller".to_string()
            } else {
                format!("Xbox Controller #{}", slot + 1)
            },
            driver_id: "xinput".to_string(),
            kind: PeripheralKind::Controller,
            connection: if wired {
                ConnectionKind::UsbCable
            } else {
                ConnectionKind::XboxAdapter
            },
            status: if wired {
                DeviceStatus::Charging
            } else if percent == 100 {
                DeviceStatus::Full
            } else {
                DeviceStatus::Online
            },
            capabilities: PeripheralCapabilities::BATTERY | PeripheralCapabilities::CHARGING,
            battery: Some(BatteryState::live(percent, wired)),
            dpi: None,
            updated_at: Utc::now(),
        });
    }
    out
}

#[cfg(not(windows))]
pub fn poll_xinput_controllers() -> Vec<PeripheralState> {
    Vec::new()
}
