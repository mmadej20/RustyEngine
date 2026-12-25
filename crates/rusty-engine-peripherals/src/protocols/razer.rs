use std::time::Duration;

use chrono::Utc;
use rusty_engine_core::peripherals::{
    BatteryState, ConnectionKind, DeviceStatus, MouseDpiState, PeripheralCapabilities,
    PeripheralKind, PeripheralState,
};

use crate::hid_transport::{HidDeviceInfo, HidHandle, HidTransport};

pub const VENDOR_RAZER: u16 = 0x1532;

/// Known Razer BlackShark V3 / V3 Pro PIDs that must not be polled more often than every 5 minutes.
pub fn is_razer_rate_limited_headset(pid: u16) -> bool {
    matches!(pid, 0x0577..=0x0579)
}

/// Builds a standard 90-byte Razer HID Feature Report (plus leading report ID 0x00 = 91 bytes).
pub fn build_razer_feature_report(tx_id: u8, class: u8, cmd: u8, data_size: u8) -> [u8; 91] {
    build_razer_feature_report_with_arg(tx_id, class, cmd, data_size, 0x00)
}

fn build_razer_feature_report_with_arg(
    tx_id: u8,
    class: u8,
    cmd: u8,
    data_size: u8,
    arg0: u8,
) -> [u8; 91] {
    let mut pkt = [0u8; 91];
    pkt[0] = 0x00; // Report ID
    pkt[1] = 0x00; // Status (new command)
    pkt[2] = tx_id;
    pkt[6] = data_size;
    pkt[7] = class;
    pkt[8] = cmd;
    pkt[9] = arg0;
    // CRC is XOR of bytes 3..89 (indices 3..=88 in 1-indexed payload -> pkt[3..89])
    let mut crc = 0u8;
    for &b in &pkt[3..89] {
        crc ^= b;
    }
    pkt[89] = crc;
    pkt
}

/// Parses a Razer 91-byte Feature Report battery reply (`class=0x07, cmd=0x80`).
/// Battery is reported in byte 10 (payload[9]) on a 0..=255 scale.
pub fn parse_razer_battery_reply(reply: &[u8]) -> Option<u8> {
    if reply.len() < 90 {
        return None;
    }
    let off = if reply.len() == 91 { 1 } else { 0 };
    if reply[off] != 0x02 {
        // 0x02 == command succeeded
        return None;
    }
    let raw = reply[off + 9];
    let pct = ((u16::from(raw) * 100) / 255).min(100) as u8;
    Some(pct)
}

/// Parses a Razer charging reply (`class=0x07, cmd=0x84`), byte 10 == 1 means charging.
pub fn parse_razer_charging_reply(reply: &[u8]) -> Option<bool> {
    if reply.len() < 90 {
        return None;
    }
    let off = if reply.len() == 91 { 1 } else { 0 };
    if reply[off] != 0x02 {
        return None;
    }
    Some(reply[off + 9] != 0)
}

/// Parses a Razer DPI reply (`class=0x04, cmd=0x85`): big-endian u16 dpi_x at [9..11], dpi_y at [11..13].
pub fn parse_razer_dpi_reply(reply: &[u8]) -> Option<(u32, Option<u32>)> {
    if reply.len() < 90 {
        return None;
    }
    let off = if reply.len() == 91 { 1 } else { 0 };
    if reply[off] != 0x02 {
        return None;
    }
    let x = u16::from_be_bytes([reply[off + 9], reply[off + 10]]);
    let y = u16::from_be_bytes([reply[off + 11], reply[off + 12]]);
    if !(100..=35_000).contains(&x) {
        return None;
    }
    let dpi_y = if y != x && (100..=35_000).contains(&y) {
        Some(u32::from(y))
    } else {
        None
    };
    Some((u32::from(x), dpi_y))
}

fn razer_exchange(
    handle: &mut dyn HidHandle,
    tx_id: u8,
    class: u8,
    cmd: u8,
    data_size: u8,
    arg0: u8,
) -> Option<[u8; 91]> {
    let req = build_razer_feature_report_with_arg(tx_id, class, cmd, data_size, arg0);
    handle.send_feature_report(&req).ok()?;
    std::thread::sleep(Duration::from_millis(35));
    let mut reply = [0u8; 91];
    handle.get_feature_report(0x00, &mut reply).ok()?;
    if reply[7] != class || reply[8] != cmd {
        return None;
    }
    Some(reply)
}

fn classify_razer_kind(pid: u16, name: &str) -> PeripheralKind {
    let lower = name.to_ascii_lowercase();
    if lower.contains("blackshark")
        || lower.contains("barracuda")
        || lower.contains("kraken")
        || lower.contains("nari")
        || (0x0500..=0x05FF).contains(&pid)
    {
        PeripheralKind::Headset
    } else if lower.contains("blackwidow")
        || lower.contains("deathstalker")
        || lower.contains("pro type")
        || lower.contains("joro")
        || (0x0200..=0x02FF).contains(&pid)
    {
        PeripheralKind::Keyboard
    } else {
        PeripheralKind::Mouse
    }
}

pub fn poll_razer_devices(
    transport: &dyn HidTransport,
    devices: &[HidDeviceInfo],
    allow_slow_headsets: bool,
) -> Vec<PeripheralState> {
    let mut out = Vec::new();
    let mut seen_pids = Vec::new();

    for dev in devices {
        if dev.vendor_id != VENDOR_RAZER
            || seen_pids.contains(&dev.product_id)
            || dev.feature_report_len < 90
        {
            continue;
        }
        if is_razer_rate_limited_headset(dev.product_id) && !allow_slow_headsets {
            continue;
        }

        let Ok(mut handle) = transport.open(&dev.path, false) else {
            continue;
        };

        let mut battery_pct = None;
        let mut charging = false;
        let mut dpi = None;

        // Try standard Razer transaction IDs (0x1F for modern HyperSpeed, 0x3F for legacy).
        for tx_id in [0x1F, 0x3F] {
            if let Some(rep) = razer_exchange(handle.as_mut(), tx_id, 0x07, 0x80, 0x02, 0x00)
                && let Some(pct) = parse_razer_battery_reply(&rep)
            {
                battery_pct = Some(pct);
                if let Some(chg_rep) =
                    razer_exchange(handle.as_mut(), tx_id, 0x07, 0x84, 0x02, 0x00)
                    && let Some(c) = parse_razer_charging_reply(&chg_rep)
                {
                    charging = c;
                }
                // VARSTORE = 0x01 for Razer DPI query (class 0x04, cmd 0x85)
                if let Some(dpi_rep) =
                    razer_exchange(handle.as_mut(), tx_id, 0x04, 0x85, 0x07, 0x01)
                    && let Some((dx, dy)) = parse_razer_dpi_reply(&dpi_rep)
                {
                    dpi = Some(MouseDpiState {
                        dpi_x: dx,
                        dpi_y: dy,
                        stage: None,
                        polling_rate_hz: None,
                        changed_at_ms: 0,
                    });
                }
                break;
            }
        }

        let Some(pct) = battery_pct else {
            continue;
        };
        seen_pids.push(dev.product_id);

        let name = dev
            .product_string
            .clone()
            .unwrap_or_else(|| format!("Razer Device ({:04X})", dev.product_id));
        let kind = classify_razer_kind(dev.product_id, &name);

        let mut caps = PeripheralCapabilities::BATTERY | PeripheralCapabilities::CHARGING;
        if dpi.is_some() {
            caps |= PeripheralCapabilities::DPI;
        }

        let status = if charging {
            DeviceStatus::Charging
        } else if pct == 0 {
            DeviceStatus::Asleep
        } else if pct == 100 {
            DeviceStatus::Full
        } else {
            DeviceStatus::Online
        };

        out.push(PeripheralState {
            id: format!("razer:{:04x}", dev.product_id),
            default_name: name,
            driver_id: "razer".to_string(),
            kind,
            connection: ConnectionKind::Dongle24Ghz,
            status,
            capabilities: caps,
            battery: if pct == 0 && !charging {
                None
            } else {
                Some(BatteryState::live(pct, charging))
            },
            dpi,
            updated_at: Utc::now(),
        });
    }

    out
}
