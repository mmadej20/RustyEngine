use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Utc;
use rusty_engine_core::peripherals::{
    BatteryState, ConnectionKind, DeviceStatus, MouseDpiState, PeripheralCapabilities,
    PeripheralKind, PeripheralState,
};

use crate::hid_transport::{HidDeviceInfo, HidTransport};

pub const VENDOR_PIXART: u16 = 0x093A;
pub const PID_WIRELESS_DONGLE: u16 = 0x522C;
pub const PID_USB_CABLE: u16 = 0x622C;
pub const USAGE_PAGE_INCOTT: u16 = 0xFF05;
pub const USAGE_INCOTT: u16 = 0x0001;
pub const REPORT_ID: u8 = 0x09;

/// Hardware polling rate table for Incott mice.
const RATE_HW: [u16; 7] = [1000, 500, 250, 125, 8000, 4000, 2000];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncottReceiverKind {
    Unknown,
    Standard,
    EightK,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncottSensor {
    Paw3395,
    Paw3950,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncottStatusLayout {
    Unknown,
    Packed,
    Legacy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IncottDeviceInfo {
    pub model_name: &'static str,
    pub receiver_kind: IncottReceiverKind,
    pub sensor: IncottSensor,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncottParsedStatus {
    pub percent_raw: u8,
    pub charging: bool,
    pub dpi_x: Option<u32>,
    pub dpi_y: Option<u32>,
    pub dpi_stage: Option<u8>,
    pub polling_rate_hz: Option<u16>,
    pub layout: IncottStatusLayout,
}

pub fn matches_incott(info: &HidDeviceInfo) -> bool {
    info.vendor_id == VENDOR_PIXART
        && matches!(info.product_id, PID_WIRELESS_DONGLE | PID_USB_CABLE)
        && info.usage_page == USAGE_PAGE_INCOTT
        && info.usage == USAGE_INCOTT
        && info.feature_report_len >= 9
}

pub fn model_name_from_code(code: u8) -> &'static str {
    match code {
        1 => "Incott Ghero",
        2 | 4 => "Incott G23",
        3 | 5 => "Incott G24",
        6 => "Incott Zero 29",
        8 | 12 | 14 => "Incott G23 V2 Pro",
        9 => "Incott Zero 39",
        13 => "Incott G39",
        _ => "Incott Mouse",
    }
}

/// Decodes Feature Report 0x09 0x8F (device info).
/// Layout: [0]=0x09, [1]=0x8F, [2]=0x01, [3]=model_code, [4]=receiver_kind (2 = 8K), [5]=sensor.
pub fn parse_device_info_reply(reply: &[u8]) -> Option<IncottDeviceInfo> {
    if reply.len() < 5 || reply[0] != REPORT_ID || reply[1] != 0x8F || reply[2] != 0x01 {
        return None;
    }
    let model_name = model_name_from_code(reply[3]);
    let receiver_kind = if reply[4] == 2 {
        IncottReceiverKind::EightK
    } else {
        IncottReceiverKind::Standard
    };
    let sensor = if reply.get(5).copied() == Some(241) || matches!(reply[3], 8 | 12 | 14) {
        IncottSensor::Paw3950
    } else {
        IncottSensor::Paw3395
    };
    Some(IncottDeviceInfo {
        model_name,
        receiver_kind,
        sensor,
    })
}

/// Converts Incott PAW3950 / PAW3395 hardware DPI register value into real UI DPI.
/// PixArt PAW3395/PAW3950 step encoding: 50 DPI steps up to 30 000 (PAW3950: 50 DPI up to 30k, 100 DPI above).
pub fn decode_incott_hw_dpi(hw_value: u16, sensor: IncottSensor) -> Option<u32> {
    let max_dpi = match sensor {
        IncottSensor::Paw3950 => 45_000,
        IncottSensor::Paw3395 => 32_000,
    };
    // Hardware step value is (dpi / 50) - 1 for standard 50-DPI range (50..30000),
    // and above 30000 on PAW3950 steps by 100 DPI.
    let dpi = match sensor {
        IncottSensor::Paw3950 if hw_value > 599 => 30_000 + u32::from(hw_value - 599) * 100,
        _ => (u32::from(hw_value) + 1) * 50,
    };
    if (50..=max_dpi).contains(&dpi) {
        Some(dpi)
    } else {
        None
    }
}

/// Decodes a pushed Input Report 0x09 frame from the Incott mouse.
/// Supports both packed firmware 1.3.8+/1.4.x frames (battery + charging + live DPI + polling rate)
/// and legacy 5-byte frames.
pub fn parse_input_status_report(
    frame: &[u8],
    settled_layout: &mut IncottStatusLayout,
    sensor: IncottSensor,
) -> Option<IncottParsedStatus> {
    if frame.len() < 8 || frame[0] != REPORT_ID {
        return None;
    }
    let d = &frame[1..];
    if d[..7].iter().all(|&b| b == 0) {
        return None;
    }

    let fits_packed =
        (d[0] & 0x7F) <= 100 && (d[1] & 0x0F) <= 6 && (d[1] >> 4) <= 5 && (d[2] & 0x3F) <= 30;
    let fits_legacy = d[0] <= 1 && d[1] <= 100 && d[2] <= 5 && d[3] <= 6 && d[5] == 0 && d[6] == 0;

    if !fits_packed && !fits_legacy {
        return None;
    }

    let use_layout = if fits_packed != fits_legacy {
        let detected = if fits_packed {
            IncottStatusLayout::Packed
        } else {
            IncottStatusLayout::Legacy
        };
        *settled_layout = detected;
        detected
    } else if *settled_layout != IncottStatusLayout::Unknown {
        *settled_layout
    } else {
        IncottStatusLayout::Legacy
    };

    match use_layout {
        IncottStatusLayout::Legacy => Some(IncottParsedStatus {
            percent_raw: d[1].min(100),
            charging: d[0] != 0,
            dpi_x: None,
            dpi_y: None,
            dpi_stage: Some(d[2]),
            polling_rate_hz: RATE_HW.get(usize::from(d[3])).copied(),
            layout: IncottStatusLayout::Legacy,
        }),
        IncottStatusLayout::Packed | IncottStatusLayout::Unknown => {
            let percent_raw = (d[0] & 0x7F).min(100);
            let charging = (d[0] & 0x80) != 0;
            let rate_idx = usize::from(d[1] & 0x0F);
            let dpi_stage = Some((d[1] >> 4) & 0x0F);
            let dpi_x_hw = u16::from(d[4]) | (u16::from(d[3] & 0x0F) << 8);
            let dpi_y_hw = u16::from(d[5]) | (u16::from(d[3] >> 4) << 8);
            let dpi_x = decode_incott_hw_dpi(dpi_x_hw, sensor);
            let dpi_y = decode_incott_hw_dpi(dpi_y_hw, sensor).filter(|&y| Some(y) != dpi_x);

            Some(IncottParsedStatus {
                percent_raw,
                charging,
                dpi_x,
                dpi_y,
                dpi_stage,
                polling_rate_hz: RATE_HW.get(rate_idx).copied(),
                layout: IncottStatusLayout::Packed,
            })
        }
    }
}

/// Decodes Feature Report 0x09 0x89 reply (live on USB cable / non-8K dongle).
pub fn parse_feature_battery_reply(reply: &[u8]) -> Option<(u8, bool)> {
    if reply.len() < 4 || reply[0] != REPORT_ID || reply[1] != 0x89 {
        return None;
    }
    if (reply[2] | reply[3]) == 0 {
        return None;
    }
    let pct = reply[2] & 0x7F;
    if pct > 100 {
        return None;
    }
    let charging = (reply[2] & 0x80) != 0;
    Some((pct, charging))
}

/// Optional Li-ion voltage discharge curve correction for Incott PixArt firmware.
/// Smoothly inverts the firmware two-step load-compensation jump (57% -> 45%) and ~94% cap
/// without creating a cliff for newer firmware that reports intermediate 46%..=56% values.
pub fn calibrate_incott_li_ion(raw_fw_percent: u8, charging: bool, wired: bool) -> (u8, bool) {
    let raw = raw_fw_percent.min(100);
    if wired && !charging && raw >= 85 {
        return (100, true);
    }
    // While actively charging, terminal voltage is elevated by the charger rather than sagging
    // under discharge load, so do not add discharge-sag ADC compensation on top of raw firmware %.
    if charging {
        return (raw.min(99), false);
    }
    // Smoothly invert firmware compensation: adc >= 528 subtracted 10, < 528 subtracted 28.
    let adc = firmware_percent_to_adc(raw);
    let voltage = (4.2 * adc) / 590.0;

    const CURVE: [(f64, f64); 14] = [
        (3.20, 0.0),
        (3.30, 1.0),
        (3.40, 3.0),
        (3.50, 6.0),
        (3.60, 12.0),
        (3.65, 19.0),
        (3.70, 29.0),
        (3.75, 40.0),
        (3.80, 50.0),
        (3.85, 58.0),
        (3.90, 67.0),
        (4.00, 79.0),
        (4.10, 90.0),
        (4.20, 100.0),
    ];

    let pct = if voltage <= CURVE[0].0 {
        0
    } else if voltage >= CURVE[CURVE.len() - 1].0 {
        100
    } else {
        let mut out = 100u8;
        for w in CURVE.windows(2) {
            let (v0, p0) = w[0];
            let (v1, p1) = w[1];
            if voltage <= v1 {
                let interp = p0 + (p1 - p0) * (voltage - v0) / (v1 - v0);
                out = interp.round().clamp(0.0, 100.0) as u8;
                break;
            }
        }
        out
    };

    (pct, false)
}

/// Piecewise-continuous inverse of Incott firmware linear ADC mapping (`422..=590` -> `0..=100%`)
/// with two-step load compensation (`-28` below ADC 528, `-10` at/above ADC 528).
/// Linearly bridges the `46..=56` transition band so newer PAW3950 firmware never drops off a cliff.
fn firmware_percent_to_adc(target: u8) -> f64 {
    let t = f64::from(target.min(100));
    if target <= 45 {
        422.0 + t * 1.68 + 28.0
    } else if target < 57 {
        const ADC_AT_45: f64 = 422.0 + 45.0 * 1.68 + 28.0; // 525.60
        const ADC_AT_57: f64 = 422.0 + 57.0 * 1.68 + 10.0; // 527.76
        ADC_AT_45 + (ADC_AT_57 - ADC_AT_45) * ((t - 45.0) / 12.0)
    } else {
        (422.0 + t * 1.68 + 10.0).min(590.0)
    }
}

/// How long a silent Incott 8K dongle stays `Online` after the last pushed `0x09` status frame
/// before transitioning to `DeviceStatus::Asleep` (the mouse only pushes periodically, not every 2s).
pub const INCOTT_ONLINE_GRACE: Duration = Duration::from_secs(90);
/// Longer grace window when the last live frame reported active charging (mouse usually sits still
/// while charging from a wall adapter or USB hub).
pub const INCOTT_CHARGING_GRACE: Duration = Duration::from_secs(180);

#[derive(Debug, Clone)]
struct IncottLastLive {
    received_at: Instant,
    model_name: &'static str,
    connection: ConnectionKind,
    wired: bool,
    raw_percent: u8,
    charging: bool,
    dpi: Option<MouseDpiState>,
}

/// Per-session persistent state for Incott mice:
/// - Keeps open `0xFF05` HID handles across polling intervals so Windows `hidclass.sys` queues
///   100% of passive Input Report `0x09` packets (8K battery & live DPI changes) between polls.
/// - Caches one-shot `0x09 0x8F` device info per path (avoiding repeated control transfers on 8K dongles).
/// - Retains the last live battery/charging/DPI reading during silent intervals between passive pushes
///   so `Charging` / `Online` does not drop to `Asleep` (`is_charging=false`) 2 seconds after each frame.
/// - Tracks status layout and last DPI independently per device ID.
#[derive(Default)]
pub struct IncottSessionState {
    handles: std::collections::HashMap<String, Box<dyn crate::hid_transport::HidHandle>>,
    device_info: std::collections::HashMap<String, IncottDeviceInfo>,
    settled_layouts: std::collections::HashMap<String, IncottStatusLayout>,
    last_dpi: std::collections::HashMap<String, u32>,
    last_live: std::collections::HashMap<String, IncottLastLive>,
}

fn build_live_incott_state(
    stable_id: String,
    live: &IncottLastLive,
    dpi: Option<MouseDpiState>,
    use_li_ion_curve: bool,
) -> PeripheralState {
    let (eff_pct, is_full) = if use_li_ion_curve {
        calibrate_incott_li_ion(live.raw_percent, live.charging, live.wired)
    } else {
        (
            live.raw_percent,
            live.wired && !live.charging && live.raw_percent >= 95,
        )
    };
    let status = if live.charging {
        DeviceStatus::Charging
    } else if is_full {
        DeviceStatus::Full
    } else {
        DeviceStatus::Online
    };

    PeripheralState {
        id: stable_id,
        default_name: live.model_name.to_string(),
        driver_id: "incott".to_string(),
        kind: PeripheralKind::Mouse,
        connection: live.connection,
        status,
        capabilities: PeripheralCapabilities::BATTERY
            | PeripheralCapabilities::CHARGING
            | PeripheralCapabilities::DPI
            | PeripheralCapabilities::POLLING_RATE,
        battery: Some(BatteryState {
            percent: Some(eff_pct),
            raw_percent: Some(live.raw_percent),
            is_charging: live.charging,
            is_full,
            is_cached: false,
            parts: Vec::new(),
        }),
        dpi,
        updated_at: Utc::now(),
    }
}

/// Polls Incott mice over USB HID (read-only).
/// On 8K receivers, keeps the HID handle open so queued passive Input Report `0x09` frames
/// (battery + live DPI) are drained reliably without dropping events between polls.
/// Never emits 0% when mouse is asleep — signals `DeviceStatus::Asleep` so cache retains last known %.
pub fn poll_incott_devices(
    transport: &dyn HidTransport,
    devices: &[HidDeviceInfo],
    use_li_ion_curve: bool,
    session: &mut IncottSessionState,
) -> Vec<PeripheralState> {
    poll_incott_devices_at(
        transport,
        devices,
        use_li_ion_curve,
        session,
        Instant::now(),
    )
}

/// Deterministic timestamp variant of [`poll_incott_devices`] (used by tests to verify sleep grace windows).
pub fn poll_incott_devices_at(
    transport: &dyn HidTransport,
    devices: &[HidDeviceInfo],
    use_li_ion_curve: bool,
    session: &mut IncottSessionState,
    now: Instant,
) -> Vec<PeripheralState> {
    let mut out = Vec::new();

    // Prune stale persistent handles for devices that were unplugged.
    let active_paths: std::collections::HashSet<&str> =
        devices.iter().map(|d| d.path.as_str()).collect();
    session
        .handles
        .retain(|p, _| active_paths.contains(p.as_str()));
    session
        .device_info
        .retain(|p, _| active_paths.contains(p.as_str()));
    let active_ids: std::collections::HashSet<String> = devices
        .iter()
        .filter(|d| matches_incott(d))
        .map(|d| format!("incott:{:04x}", d.product_id))
        .collect();
    session.last_live.retain(|id, _| active_ids.contains(id));

    let mut cable_reported_live = false;

    for pid in [PID_USB_CABLE, PID_WIRELESS_DONGLE] {
        let is_cable = pid == PID_USB_CABLE;
        // If USB cable already reported a live mouse reading, skip the companion 2.4 GHz dongle
        // so charging on cable while the dongle stays plugged in never emits a duplicate mouse.
        if !is_cable && cable_reported_live {
            continue;
        }

        // Try matching collections in reverse order (on USB cable, first FF05 collection may reject SET_FEATURE).
        let mut candidates: Vec<&HidDeviceInfo> = devices
            .iter()
            .filter(|d| d.product_id == pid && matches_incott(d))
            .collect();
        candidates.reverse();

        for dev in candidates {
            if !session.handles.contains_key(&dev.path) {
                let Ok(opened) = transport.open(&dev.path, true) else {
                    continue;
                };
                session.handles.insert(dev.path.clone(), opened);
            }

            let Some(handle) = session.handles.get_mut(&dev.path) else {
                continue;
            };

            // 1. Read device info (0x09 0x8F) once per connected HID path (cache only after a valid reply).
            let dev_info = if let Some(cached) = session.device_info.get(&dev.path).copied() {
                cached
            } else {
                let mut parsed_info = IncottDeviceInfo {
                    model_name: "Incott G23 V2 Pro",
                    receiver_kind: IncottReceiverKind::Unknown,
                    sensor: IncottSensor::Paw3950,
                };
                let feat_len = if dev.feature_report_len >= 9 {
                    dev.feature_report_len
                } else {
                    9
                };
                let mut req_info = vec![0u8; feat_len];
                req_info[0] = REPORT_ID;
                req_info[1] = 0x8F;
                if handle.send_feature_report(&req_info).is_ok() {
                    std::thread::sleep(Duration::from_millis(20));
                    let mut reply = vec![0u8; feat_len];
                    if handle.get_feature_report(REPORT_ID, &mut reply).is_ok()
                        && let Some(parsed) = parse_device_info_reply(&reply)
                    {
                        parsed_info = parsed;
                        session.device_info.insert(dev.path.clone(), parsed_info);
                    }
                }
                parsed_info
            };

            let stable_id = format!("incott:{:04x}", pid);
            let settled_layout = session
                .settled_layouts
                .entry(stable_id.clone())
                .or_insert(IncottStatusLayout::Unknown);

            // 2. Drain any queued pushed Input Report 0x09 frames (carries live battery + live DPI on 8K!).
            let mut push_reading: Option<IncottParsedStatus> = None;
            let in_len = if dev.input_report_len >= 9 {
                dev.input_report_len
            } else {
                9
            };
            let mut in_buf = vec![0u8; in_len];
            let mut io_broken = false;
            for attempt in 0..8 {
                let wait = if attempt == 0 {
                    Duration::from_millis(45)
                } else {
                    Duration::from_millis(8)
                };
                match handle.read_input(&mut in_buf, wait) {
                    Ok(n) if n > 0 => {
                        if let Some(parsed) =
                            parse_input_status_report(&in_buf[..n], settled_layout, dev_info.sensor)
                        {
                            push_reading = Some(parsed);
                        }
                    }
                    Ok(_) | Err(crate::hid_transport::HidError::Timeout) => break,
                    Err(_) => {
                        io_broken = true;
                        break;
                    }
                }
            }

            if io_broken {
                session.handles.remove(&dev.path);
                session.last_live.remove(&stable_id);
                continue;
            }

            // 3. On cable or non-8K dongle, fall back to Feature Report 0x09 0x89 if no push arrived.
            let mut feature_reading: Option<(u8, bool)> = None;
            if push_reading.is_none()
                && (is_cable || dev_info.receiver_kind != IncottReceiverKind::EightK)
            {
                let feat_len = if dev.feature_report_len >= 9 {
                    dev.feature_report_len
                } else {
                    9
                };
                let mut req_bat = vec![0u8; feat_len];
                req_bat[0] = REPORT_ID;
                req_bat[1] = 0x89;
                if handle.send_feature_report(&req_bat).is_ok() {
                    let mut reply = vec![0u8; feat_len];
                    for _ in 0..4 {
                        std::thread::sleep(Duration::from_millis(30));
                        if handle.get_feature_report(REPORT_ID, &mut reply).is_err() {
                            break;
                        }
                        if let Some(parsed) = parse_feature_battery_reply(&reply) {
                            feature_reading = Some(parsed);
                            break;
                        }
                    }
                }
            }

            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);

            let connection = if is_cable {
                ConnectionKind::UsbCable
            } else {
                ConnectionKind::Dongle24Ghz
            };

            let state = if let Some(push) = push_reading {
                let last_dpi = session.last_dpi.get(&stable_id).copied();
                let dpi_state = push.dpi_x.map(|dx| {
                    let changed_at_ms = if last_dpi != Some(dx) {
                        session.last_dpi.insert(stable_id.clone(), dx);
                        now_ms
                    } else {
                        0
                    };
                    MouseDpiState {
                        dpi_x: dx,
                        dpi_y: push.dpi_y,
                        stage: push.dpi_stage,
                        polling_rate_hz: push.polling_rate_hz,
                        changed_at_ms,
                    }
                });

                let mut stored_dpi = dpi_state.clone();
                if let Some(d) = stored_dpi.as_mut() {
                    d.changed_at_ms = 0;
                }
                let live = IncottLastLive {
                    received_at: now,
                    model_name: dev_info.model_name,
                    connection,
                    wired: is_cable,
                    raw_percent: push.percent_raw,
                    charging: push.charging,
                    dpi: stored_dpi,
                };
                session.last_live.insert(stable_id.clone(), live.clone());

                if is_cable {
                    cable_reported_live = true;
                }

                build_live_incott_state(stable_id, &live, dpi_state, use_li_ion_curve)
            } else if let Some((raw_pct, charging)) = feature_reading {
                // On wireless dongle, 0% without charging from 0x89 means mouse is asleep/off -> keep cache!
                if !is_cable && raw_pct == 0 && !charging {
                    session.last_live.remove(&stable_id);
                    PeripheralState {
                        id: stable_id,
                        default_name: dev_info.model_name.to_string(),
                        driver_id: "incott".to_string(),
                        kind: PeripheralKind::Mouse,
                        connection,
                        status: DeviceStatus::Asleep,
                        capabilities: PeripheralCapabilities::BATTERY
                            | PeripheralCapabilities::CHARGING
                            | PeripheralCapabilities::DPI
                            | PeripheralCapabilities::POLLING_RATE,
                        battery: None,
                        dpi: None,
                        updated_at: Utc::now(),
                    }
                } else {
                    let prev_dpi = session
                        .last_live
                        .get(&stable_id)
                        .and_then(|l| l.dpi.clone());
                    let live = IncottLastLive {
                        received_at: now,
                        model_name: dev_info.model_name,
                        connection,
                        wired: is_cable,
                        raw_percent: raw_pct,
                        charging,
                        dpi: prev_dpi.clone(),
                    };
                    session.last_live.insert(stable_id.clone(), live.clone());
                    if is_cable {
                        cable_reported_live = true;
                    }
                    build_live_incott_state(stable_id, &live, prev_dpi, use_li_ion_curve)
                }
            } else if let Some(prev) = session.last_live.get(&stable_id).cloned()
                && now.saturating_duration_since(prev.received_at)
                    < if prev.charging {
                        INCOTT_CHARGING_GRACE
                    } else {
                        INCOTT_ONLINE_GRACE
                    }
            {
                // Still within grace window between periodic 8K status pushes: preserve live Online/Charging!
                if is_cable {
                    cable_reported_live = true;
                }
                build_live_incott_state(stable_id, &prev, prev.dpi.clone(), use_li_ion_curve)
            } else {
                // Grace window expired (or never pushed since startup) -> Asleep (cache retains last % & DPI!).
                session.last_live.remove(&stable_id);
                PeripheralState {
                    id: stable_id,
                    default_name: dev_info.model_name.to_string(),
                    driver_id: "incott".to_string(),
                    kind: PeripheralKind::Mouse,
                    connection,
                    status: DeviceStatus::Asleep,
                    capabilities: PeripheralCapabilities::BATTERY
                        | PeripheralCapabilities::CHARGING
                        | PeripheralCapabilities::DPI
                        | PeripheralCapabilities::POLLING_RATE,
                    battery: None,
                    dpi: None,
                    updated_at: Utc::now(),
                }
            };

            out.push(state);
            break;
        }
    }

    out
}
