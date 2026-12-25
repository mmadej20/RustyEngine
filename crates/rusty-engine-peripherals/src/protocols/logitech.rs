use std::time::Duration;

use chrono::Utc;
use rusty_engine_core::peripherals::{
    BatteryState, ConnectionKind, DeviceStatus, MouseDpiState, PeripheralCapabilities,
    PeripheralKind, PeripheralState,
};

use crate::hid_transport::{HidDeviceInfo, HidHandle, HidTransport};

pub const VENDOR_LOGITECH: u16 = 0x046D;
pub const USAGE_PAGE_HIDPP: u16 = 0xFF00;

const HIDPP_SHORT_REPORT: u8 = 0x10;
const HIDPP_LONG_REPORT: u8 = 0x11;
const SW_ID: u8 = 0x0A;

// Standard HID++ 2.0 feature IDs
const FEAT_ROOT: u16 = 0x0000;
const FEAT_BATTERY_STATUS: u16 = 0x1000;
const FEAT_UNIFIED_BATTERY: u16 = 0x1004;
const FEAT_ADJUSTABLE_DPI: u16 = 0x2201;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HidppBatteryReply {
    pub percent: u8,
    pub charging: bool,
}

/// Decodes HID++ 2.0 feature 0x1000 (Battery Status) or 0x1004 (Unified Battery) response payload.
pub fn parse_hidpp_battery_reply(feature_id: u16, payload: &[u8]) -> Option<HidppBatteryReply> {
    if payload.len() < 7 {
        return None;
    }
    match feature_id {
        FEAT_UNIFIED_BATTERY => {
            let pct = payload[4].min(100);
            let status = payload[6];
            // 0 = discharging, 1 = recharging, 2 = almost full, 3 = full
            let charging = matches!(status, 1 | 2);
            Some(HidppBatteryReply {
                percent: pct,
                charging,
            })
        }
        FEAT_BATTERY_STATUS => {
            let pct = payload[4].min(100);
            let status = payload[6];
            let charging = matches!(status, 1 | 2 | 3);
            Some(HidppBatteryReply {
                percent: pct,
                charging,
            })
        }
        _ => None,
    }
}

/// Decodes HID++ 2.0 feature 0x2201 (Adjustable DPI) `getSensorDpi` response (function 1).
/// Response bytes: [4] = sensor_idx, [5..7] = current DPI (big-endian u16).
pub fn parse_hidpp_dpi_reply(payload: &[u8]) -> Option<u32> {
    if payload.len() < 7 {
        return None;
    }
    let dpi = u16::from_be_bytes([payload[5], payload[6]]);
    if (100..=44_000).contains(&dpi) {
        Some(u32::from(dpi))
    } else {
        None
    }
}

fn classify_logitech_kind(name: &str) -> PeripheralKind {
    let lower = name.to_ascii_lowercase();
    if lower.contains("headset")
        || lower.contains("g733")
        || lower.contains("g535")
        || lower.contains("g533")
        || lower.contains("g935")
        || lower.contains("g522")
        || lower.contains("g325")
        || lower.contains("pro x")
        || lower.contains("astro")
    {
        PeripheralKind::Headset
    } else if lower.contains("keyboard")
        || lower.contains("keys")
        || lower.contains("g915")
        || lower.contains("g715")
        || lower.contains("k380")
        || lower.contains("k780")
    {
        PeripheralKind::Keyboard
    } else {
        PeripheralKind::Mouse
    }
}

fn hidpp_exchange(
    handle: &mut dyn HidHandle,
    msg: &[u8],
    dev_idx: u8,
    feat_idx: u8,
) -> Option<Vec<u8>> {
    handle.write_output(msg).ok()?;
    let mut buf = [0u8; 20];
    for _ in 0..4 {
        let Ok(n) = handle.read_input(&mut buf, Duration::from_millis(120)) else {
            break;
        };
        if n >= 7
            && matches!(buf[0], HIDPP_SHORT_REPORT | HIDPP_LONG_REPORT)
            && buf[1] == dev_idx
            && buf[2] == feat_idx
        {
            return Some(buf[..n].to_vec());
        }
    }
    None
}

fn resolve_feature_index(handle: &mut dyn HidHandle, dev_idx: u8, feature_id: u16) -> Option<u8> {
    let mut msg = [0u8; 7];
    msg[0] = HIDPP_SHORT_REPORT;
    msg[1] = dev_idx;
    msg[2] = FEAT_ROOT as u8;
    msg[3] = SW_ID; // function 0: getFeature
    let [hi, lo] = feature_id.to_be_bytes();
    msg[4] = hi;
    msg[5] = lo;
    let reply = hidpp_exchange(handle, &msg, dev_idx, 0x00)?;
    let idx = reply.get(4).copied()?;
    if idx == 0 { None } else { Some(idx) }
}

/// Polls Logitech HID++ 2.0 receivers and direct devices (Unifying, Bolt, LIGHTSPEED, USB).
/// Supports mice (with live DPI via 0x2201!), keyboards, and headsets.
pub fn poll_logitech_devices(
    transport: &dyn HidTransport,
    devices: &[HidDeviceInfo],
) -> Vec<PeripheralState> {
    let mut out = Vec::new();
    let mut seen_paths = Vec::new();

    for dev in devices {
        if dev.vendor_id != VENDOR_LOGITECH
            || dev.usage_page != USAGE_PAGE_HIDPP
            || seen_paths.contains(&dev.path)
        {
            continue;
        }
        // Prefer the HID++ long/short report collection (usage 0x0001 or 0x0002).
        if !matches!(dev.usage, 0x0001 | 0x0002) {
            continue;
        }
        let Ok(mut handle) = transport.open(&dev.path, true) else {
            continue;
        };
        seen_paths.push(dev.path.clone());

        // Receivers use device indices 1..=6; direct USB/single dongles often answer on 0xFF or 0x01.
        let indices: &[u8] = if dev.product_id == 0xC52B || dev.product_id == 0xC548 {
            &[1, 2, 3, 4, 5, 6]
        } else {
            &[0xFF, 1, 2]
        };

        for &dev_idx in indices {
            let (feat_id, feat_idx) = if let Some(idx) =
                resolve_feature_index(handle.as_mut(), dev_idx, FEAT_UNIFIED_BATTERY)
            {
                (FEAT_UNIFIED_BATTERY, idx)
            } else if let Some(idx) =
                resolve_feature_index(handle.as_mut(), dev_idx, FEAT_BATTERY_STATUS)
            {
                (FEAT_BATTERY_STATUS, idx)
            } else {
                continue;
            };

            let mut query = [0u8; 7];
            query[0] = HIDPP_SHORT_REPORT;
            query[1] = dev_idx;
            query[2] = feat_idx;
            query[3] = if feat_id == FEAT_UNIFIED_BATTERY {
                0x10 | SW_ID // get_status = function 1
            } else {
                SW_ID // getBatteryLevelStatus = function 0
            };

            let Some(reply) = hidpp_exchange(handle.as_mut(), &query, dev_idx, feat_idx) else {
                continue;
            };
            let Some(bat) = parse_hidpp_battery_reply(feat_id, &reply) else {
                continue;
            };

            // Optional live DPI read for Logitech mice via HID++ 0x2201 Adjustable DPI
            let dpi_val = resolve_feature_index(handle.as_mut(), dev_idx, FEAT_ADJUSTABLE_DPI)
                .and_then(|dpi_idx| {
                    let mut q = [0u8; 7];
                    q[0] = HIDPP_SHORT_REPORT;
                    q[1] = dev_idx;
                    q[2] = dpi_idx;
                    q[3] = 0x10 | SW_ID; // getSensorDpi = function 1
                    let r = hidpp_exchange(handle.as_mut(), &q, dev_idx, dpi_idx)?;
                    parse_hidpp_dpi_reply(&r)
                });

            let base_name = dev
                .product_string
                .clone()
                .unwrap_or_else(|| format!("Logitech ({:04X})", dev.product_id));
            let kind = if dpi_val.is_some() {
                PeripheralKind::Mouse
            } else {
                classify_logitech_kind(&base_name)
            };

            let mut caps = PeripheralCapabilities::BATTERY | PeripheralCapabilities::CHARGING;
            if dpi_val.is_some() {
                caps |= PeripheralCapabilities::DPI;
            }

            let status = if bat.charging {
                DeviceStatus::Charging
            } else if bat.percent == 100 {
                DeviceStatus::Full
            } else {
                DeviceStatus::Online
            };

            out.push(PeripheralState {
                id: format!("logitech:{:04x}:{:02x}", dev.product_id, dev_idx),
                default_name: base_name,
                driver_id: "logitech-hidpp".to_string(),
                kind,
                connection: ConnectionKind::Dongle24Ghz,
                status,
                capabilities: caps,
                battery: Some(BatteryState::live(bat.percent, bat.charging)),
                dpi: dpi_val.map(|dx| MouseDpiState {
                    dpi_x: dx,
                    dpi_y: None,
                    stage: None,
                    polling_rate_hz: None,
                    changed_at_ms: 0,
                }),
                updated_at: Utc::now(),
            });

            if dev_idx == 0xFF {
                break;
            }
        }
    }

    out
}
