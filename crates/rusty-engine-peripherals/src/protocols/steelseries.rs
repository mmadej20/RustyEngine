use std::time::Duration;

use chrono::Utc;
use rusty_engine_core::peripherals::{
    BatteryState, ConnectionKind, DeviceStatus, PeripheralCapabilities, PeripheralKind,
    PeripheralState,
};

use crate::hid_transport::{HidDeviceInfo, HidTransport};

pub const VENDOR_STEELSERIES: u16 = 0x1038;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteelSeriesProtocol {
    /// Arctis Nova 5 / 5X (0x2232, 0x2253) — 64B Output [0x00, 0xB0], resp[1]=0x02 offline, resp[3]=%, resp[4]=charging
    Nova5,
    /// Arctis Nova 7 / 7X / 7P / Gen 2 / 7+ — 64B Output [0x00, 0xB0], resp[2]=level (0..4 or %), resp[3]=status
    Nova7,
    /// Arctis Nova Pro Wireless / Base Station
    NovaPro,
    /// Legacy Arctis 1 / 7 / 9 / Pro Wireless
    ArctisLegacy,
    /// Aerox / Prime / Rival wireless mice
    WirelessMouse,
    /// Apex Pro TKL Wireless Gen 3 (0x1644)
    WirelessKeyboard,
}

#[derive(Debug, Clone, Copy)]
pub struct SteelSeriesModelSpec {
    pub pid: u16,
    pub name: &'static str,
    pub kind: PeripheralKind,
    pub protocol: SteelSeriesProtocol,
    pub usage_page: u16,
    pub interface_id: Option<i32>,
}

pub const SUPPORTED_STEELSERIES: &[SteelSeriesModelSpec] = &[
    // Priority: Arctis Nova 5 / 5X (2.4 GHz dongle)
    SteelSeriesModelSpec {
        pid: 0x2232,
        name: "SteelSeries Arctis Nova 5",
        kind: PeripheralKind::Headset,
        protocol: SteelSeriesProtocol::Nova5,
        usage_page: 0xFFC0,
        interface_id: Some(3),
    },
    SteelSeriesModelSpec {
        pid: 0x2253,
        name: "SteelSeries Arctis Nova 5X",
        kind: PeripheralKind::Headset,
        protocol: SteelSeriesProtocol::Nova5,
        usage_page: 0xFFC0,
        interface_id: Some(3),
    },
    // Arctis Nova 7 / 7X / 7P / Gen 2 / 7+
    SteelSeriesModelSpec {
        pid: 0x2202,
        name: "SteelSeries Arctis Nova 7",
        kind: PeripheralKind::Headset,
        protocol: SteelSeriesProtocol::Nova7,
        usage_page: 0xFFC0,
        interface_id: Some(3),
    },
    SteelSeriesModelSpec {
        pid: 0x2206,
        name: "SteelSeries Arctis Nova 7X",
        kind: PeripheralKind::Headset,
        protocol: SteelSeriesProtocol::Nova7,
        usage_page: 0xFFC0,
        interface_id: Some(3),
    },
    SteelSeriesModelSpec {
        pid: 0x220A,
        name: "SteelSeries Arctis Nova 7P",
        kind: PeripheralKind::Headset,
        protocol: SteelSeriesProtocol::Nova7,
        usage_page: 0xFFC0,
        interface_id: Some(3),
    },
    SteelSeriesModelSpec {
        pid: 0x227A,
        name: "SteelSeries Arctis Nova 7 Gen 2",
        kind: PeripheralKind::Headset,
        protocol: SteelSeriesProtocol::Nova5,
        usage_page: 0xFFC0,
        interface_id: Some(3),
    },
    SteelSeriesModelSpec {
        pid: 0x227E,
        name: "SteelSeries Arctis Nova 7X Gen 2",
        kind: PeripheralKind::Headset,
        protocol: SteelSeriesProtocol::Nova5,
        usage_page: 0xFFC0,
        interface_id: Some(3),
    },
    SteelSeriesModelSpec {
        pid: 0x220E,
        name: "SteelSeries Arctis 7+",
        kind: PeripheralKind::Headset,
        protocol: SteelSeriesProtocol::Nova7,
        usage_page: 0xFFC0,
        interface_id: Some(3),
    },
    SteelSeriesModelSpec {
        pid: 0x12E0,
        name: "SteelSeries Arctis Nova Pro Wireless",
        kind: PeripheralKind::Headset,
        protocol: SteelSeriesProtocol::NovaPro,
        usage_page: 0xFFC0,
        interface_id: Some(4),
    },
    SteelSeriesModelSpec {
        pid: 0x12E5,
        name: "SteelSeries Arctis Nova Pro Wireless X",
        kind: PeripheralKind::Headset,
        protocol: SteelSeriesProtocol::NovaPro,
        usage_page: 0xFFC0,
        interface_id: Some(4),
    },
    SteelSeriesModelSpec {
        pid: 0x12AD,
        name: "SteelSeries Arctis 7 (2019)",
        kind: PeripheralKind::Headset,
        protocol: SteelSeriesProtocol::ArctisLegacy,
        usage_page: 0xFF43,
        interface_id: Some(5),
    },
    SteelSeriesModelSpec {
        pid: 0x12C2,
        name: "SteelSeries Arctis 9",
        kind: PeripheralKind::Headset,
        protocol: SteelSeriesProtocol::ArctisLegacy,
        usage_page: 0xFF43,
        interface_id: Some(0),
    },
    SteelSeriesModelSpec {
        pid: 0x12B3,
        name: "SteelSeries Arctis 1 Wireless",
        kind: PeripheralKind::Headset,
        protocol: SteelSeriesProtocol::ArctisLegacy,
        usage_page: 0xFF43,
        interface_id: Some(3),
    },
    // SteelSeries Wireless Mice
    SteelSeriesModelSpec {
        pid: 0x1838,
        name: "SteelSeries Aerox 3 Wireless",
        kind: PeripheralKind::Mouse,
        protocol: SteelSeriesProtocol::WirelessMouse,
        usage_page: 0xFFC0,
        interface_id: Some(3),
    },
    SteelSeriesModelSpec {
        pid: 0x1852,
        name: "SteelSeries Aerox 5 Wireless",
        kind: PeripheralKind::Mouse,
        protocol: SteelSeriesProtocol::WirelessMouse,
        usage_page: 0xFFC0,
        interface_id: Some(3),
    },
    SteelSeriesModelSpec {
        pid: 0x1856,
        name: "SteelSeries Aerox 9 Wireless",
        kind: PeripheralKind::Mouse,
        protocol: SteelSeriesProtocol::WirelessMouse,
        usage_page: 0xFFC0,
        interface_id: Some(3),
    },
    SteelSeriesModelSpec {
        pid: 0x1840,
        name: "SteelSeries Prime Wireless",
        kind: PeripheralKind::Mouse,
        protocol: SteelSeriesProtocol::WirelessMouse,
        usage_page: 0xFFC0,
        interface_id: Some(3),
    },
    // SteelSeries Wireless Keyboard
    SteelSeriesModelSpec {
        pid: 0x1644,
        name: "SteelSeries Apex Pro TKL Wireless Gen 3",
        kind: PeripheralKind::Keyboard,
        protocol: SteelSeriesProtocol::WirelessKeyboard,
        usage_page: 0xFFC0,
        interface_id: Some(3),
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteelSeriesBatteryReading {
    Offline,
    Available { percent: u8, charging: bool },
}

/// Decodes SteelSeries Arctis Nova 5 / 5X (and Gen 2 direct-percentage) 0xB0 status frame.
/// Verified against HeadsetControl `steelseries_arctis_nova_5.hpp`:
/// - `data.len() >= 16`
/// - `data[1] == 0x02` => Headset offline/disconnected
/// - `data[3]` => battery percentage (0..=100)
/// - `data[4] == 0x01` => charging
pub fn parse_nova5_status_frame(data: &[u8]) -> Option<SteelSeriesBatteryReading> {
    if data.len() < 16 {
        return None;
    }
    // Windows HID ReadFile may prepend report ID 0x00 at index 0.
    let slice = if data[0] == 0x00 && data.len() >= 17 && data[1] == 0xB0 {
        &data[1..]
    } else if data[0] == 0xB0 {
        data
    } else {
        // Ignore unrelated async input reports (e.g., volume/EQ/mute from SteelSeries GG).
        return None;
    };

    const HEADSET_OFFLINE: u8 = 0x02;
    const HEADSET_CHARGING: u8 = 0x01;

    if slice[1] == HEADSET_OFFLINE {
        return Some(SteelSeriesBatteryReading::Offline);
    }

    let level = slice[3];
    if level > 100 {
        return None;
    }
    let charging = slice[4] == HEADSET_CHARGING;
    Some(SteelSeriesBatteryReading::Available {
        percent: level,
        charging,
    })
}

/// Decodes Nova 7 / 7+ 0xB0 status frame (0..=4 discrete level or direct %).
pub fn parse_nova7_status_frame(data: &[u8]) -> Option<SteelSeriesBatteryReading> {
    if data.len() < 8 {
        return None;
    }
    let slice = if data[0] == 0x00 && data.len() >= 9 && data[1] == 0xB0 {
        &data[1..]
    } else if data[0] == 0xB0 {
        data
    } else {
        return None;
    };
    let status = slice[3];
    if status == 0x00 {
        return Some(SteelSeriesBatteryReading::Offline);
    }
    let raw_level = slice[2];
    let percent = if raw_level <= 4 {
        raw_level * 25
    } else {
        raw_level.min(100)
    };
    let charging = status == 0x01;
    Some(SteelSeriesBatteryReading::Available { percent, charging })
}

/// Decodes Arctis Nova Pro Wireless Base Station status frame (Report ID `0x06`, command `0xB0`).
/// Per HeadsetControl (`steelseries_arctis_nova_pro_wireless.hpp`):
/// - `data[6]` (`slice[5]` after stripping `0x06`) carries headset battery level (0..=8 steps)
/// - `data[15]` (`slice[14]`) carries connection status (`0x01` = offline, `0x02` = cable/charging, `0x08` = online)
pub fn parse_nova_pro_status_frame(data: &[u8]) -> Option<SteelSeriesBatteryReading> {
    if data.len() < 16 {
        return None;
    }
    let slice = if data[0] == 0x06 && data[1] == 0xB0 {
        &data[1..]
    } else if data[0] == 0xB0 {
        data
    } else {
        return None;
    };
    if slice.len() < 15 {
        return None;
    }
    let conn_status = slice[14];
    if conn_status == 0x01 || conn_status == 0x00 {
        return Some(SteelSeriesBatteryReading::Offline);
    }
    let raw = slice[5];
    let percent = if raw <= 8 {
        ((u16::from(raw) * 100) / 8).min(100) as u8
    } else {
        raw.min(100)
    };
    let charging = conn_status == 0x02;
    Some(SteelSeriesBatteryReading::Available { percent, charging })
}

/// Polls all connected SteelSeries wireless devices (Arctis Nova 5/5X, Nova 7, Nova Pro, Aerox, Apex Pro TKL Wireless).
pub fn poll_steelseries_devices(
    transport: &dyn HidTransport,
    devices: &[HidDeviceInfo],
) -> Vec<PeripheralState> {
    let mut results = Vec::new();
    let mut seen_pids = Vec::new();

    for dev in devices {
        if dev.vendor_id != VENDOR_STEELSERIES || seen_pids.contains(&dev.product_id) {
            continue;
        }
        let Some(spec) = SUPPORTED_STEELSERIES
            .iter()
            .find(|s| s.pid == dev.product_id && s.usage_page == dev.usage_page)
        else {
            continue;
        };

        if let Some(expected_if) = spec.interface_id
            && let Some(actual_if) = dev.interface_number
            && actual_if != expected_if
        {
            continue;
        }

        let Ok(mut handle) = transport.open(&dev.path, true) else {
            continue;
        };

        let reading = match spec.protocol {
            SteelSeriesProtocol::Nova5 => {
                query_nova_status(handle.as_mut(), dev, 0x00, parse_nova5_status_frame)
            }
            SteelSeriesProtocol::Nova7 => {
                query_nova_status(handle.as_mut(), dev, 0x00, parse_nova7_status_frame)
            }
            SteelSeriesProtocol::NovaPro => {
                query_nova_status(handle.as_mut(), dev, 0x06, parse_nova_pro_status_frame)
            }
            SteelSeriesProtocol::ArctisLegacy => query_arctis_legacy(handle.as_mut(), dev),
            SteelSeriesProtocol::WirelessMouse | SteelSeriesProtocol::WirelessKeyboard => {
                query_steelseries_peripheral(handle.as_mut(), dev)
            }
        };

        let Some(reading) = reading else {
            continue;
        };

        seen_pids.push(dev.product_id);
        let id = format!("steelseries:{:04x}", spec.pid);

        let (status, battery) = match reading {
            SteelSeriesBatteryReading::Offline => (DeviceStatus::Offline, None),
            SteelSeriesBatteryReading::Available { percent, charging } => {
                let st = if charging {
                    DeviceStatus::Charging
                } else if percent == 100 {
                    DeviceStatus::Full
                } else {
                    DeviceStatus::Online
                };
                (st, Some(BatteryState::live(percent, charging)))
            }
        };

        results.push(PeripheralState {
            id,
            default_name: spec.name.to_string(),
            driver_id: "steelseries".to_string(),
            kind: spec.kind,
            connection: ConnectionKind::Dongle24Ghz,
            status,
            capabilities: PeripheralCapabilities::BATTERY | PeripheralCapabilities::CHARGING,
            battery,
            dpi: None,
            updated_at: Utc::now(),
        });
    }

    results
}

fn exact_report_len(reported: usize, fallback: usize, min_len: usize) -> Option<usize> {
    if reported == 0 {
        Some(fallback)
    } else if reported < min_len {
        None
    } else {
        Some(reported)
    }
}

fn query_nova_status(
    handle: &mut dyn crate::hid_transport::HidHandle,
    dev: &HidDeviceInfo,
    report_id: u8,
    parser: fn(&[u8]) -> Option<SteelSeriesBatteryReading>,
) -> Option<SteelSeriesBatteryReading> {
    let out_len = exact_report_len(dev.output_report_len, 65, 2)?;
    let mut cmd = vec![0u8; out_len];
    cmd[0] = report_id;
    cmd[1] = 0xB0;
    handle.write_output(&cmd).ok()?;

    let in_len = exact_report_len(dev.input_report_len, 128, 16)?;
    let mut buf = vec![0u8; in_len];
    // Read up to 4 frames to skip unrelated async reports when SteelSeries GG is running.
    for _ in 0..4 {
        let Ok(n) = handle.read_input(&mut buf, Duration::from_millis(250)) else {
            break;
        };
        if n == 0 {
            continue;
        }
        if let Some(parsed) = parser(&buf[..n]) {
            return Some(parsed);
        }
    }
    None
}

fn query_arctis_legacy(
    handle: &mut dyn crate::hid_transport::HidHandle,
    dev: &HidDeviceInfo,
) -> Option<SteelSeriesBatteryReading> {
    let out_len = exact_report_len(dev.output_report_len, 32, 2)?;
    let mut cmd = vec![0u8; out_len];
    cmd[0] = 0x06;
    cmd[1] = 0x18;
    handle.write_output(&cmd).ok()?;

    let in_len = exact_report_len(dev.input_report_len, 32, 4)?;
    let mut buf = vec![0u8; in_len];
    let n = handle
        .read_input(&mut buf, Duration::from_millis(250))
        .ok()?;
    if n < 4 {
        return None;
    }
    let level = buf[2];
    if level == 0 {
        return Some(SteelSeriesBatteryReading::Offline);
    }
    Some(SteelSeriesBatteryReading::Available {
        percent: level.min(100),
        charging: buf.get(3).copied() == Some(1),
    })
}

fn query_steelseries_peripheral(
    handle: &mut dyn crate::hid_transport::HidHandle,
    dev: &HidDeviceInfo,
) -> Option<SteelSeriesBatteryReading> {
    let out_len = exact_report_len(dev.output_report_len, 65, 2)?;
    let mut cmd = vec![0u8; out_len];
    cmd[0] = 0x00;
    cmd[1] = 0xD2; // Read-only battery query for Aerox / Prime / Apex Pro TKL Wireless
    handle.write_output(&cmd).ok()?;

    let in_len = exact_report_len(dev.input_report_len, 65, 3)?;
    let mut buf = vec![0u8; in_len];
    let n = handle
        .read_input(&mut buf, Duration::from_millis(200))
        .ok()?;
    if n < 3 {
        return None;
    }
    let slice = if buf[0] == 0x00 {
        &buf[1..n]
    } else {
        &buf[..n]
    };
    let raw = slice.get(1).copied()?;
    if raw == 0 || raw > 100 {
        return None;
    }
    let charging = slice.get(2).copied().unwrap_or(0) != 0;
    Some(SteelSeriesBatteryReading::Available {
        percent: raw,
        charging,
    })
}
