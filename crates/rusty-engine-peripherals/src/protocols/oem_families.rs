use std::time::Duration;

use chrono::Utc;
use rusty_engine_core::peripherals::{
    BatteryState, ConnectionKind, DeviceStatus, PeripheralCapabilities, PeripheralKind,
    PeripheralState,
};

use crate::hid_transport::{HidDeviceInfo, HidTransport};

// Vendor IDs for major community gaming ecosystems & shared OEM 2.4 GHz platforms
pub const VENDOR_CORSAIR: u16 = 0x1B1C;
pub const VENDOR_HYPERX_HP: u16 = 0x03F0;
pub const VENDOR_HYPERX_KINGSTON: u16 = 0x0951;
pub const VENDOR_ASUS_ROG: u16 = 0x0B05;
pub const VENDOR_COMPX_A: u16 = 0x25A7;
pub const VENDOR_COMPX_B: u16 = 0x3710;
pub const VENDOR_COMPX_BY: u16 = 0x3554;
pub const VENDOR_RONGYUAN: u16 = 0x3151;
pub const VENDOR_XENTA: u16 = 0x1D57;
pub const VENDOR_SONIX: u16 = 0x0C45;

/// Parses a Corsair Bragi property-get reply (`01 <src> 02 00 <val:u32 LE>`).
/// Property 0x0F returns battery in tenths of a percent (0..=1000).
pub fn parse_corsair_bragi_battery(reply: &[u8]) -> Option<u8> {
    if reply.len() < 8 || reply[0] != 0x01 || reply[2] != 0x02 || reply[3] != 0x00 {
        return None;
    }
    let tenths = u32::from_le_bytes([reply[4], reply[5], reply[6], reply[7]]);
    if tenths > 1000 {
        return None;
    }
    Some(((tenths + 5) / 10).min(100) as u8)
}

/// Parses a CompX 17-byte wireless mouse battery report (Pulsar, Lamzu, WLMouse, Scyrox, Glorious, Endgame, etc.).
/// Standard CompX reply starts with `[0x08, 0x04, ..., level, charging]`.
pub fn parse_compx_17byte_reply(reply: &[u8]) -> Option<(u8, bool)> {
    if reply.len() < 8 {
        return None;
    }
    let off = if reply[0] == 0x08 {
        0
    } else if reply.get(1) == Some(&0x08) {
        1
    } else {
        return None;
    };
    if reply.get(off + 1) != Some(&0x04) {
        return None;
    }
    let pct = reply.get(off + 6).copied()?;
    let chg = reply.get(off + 7).copied().unwrap_or(0) != 0;
    if pct > 100 {
        return None;
    }
    Some((pct, chg))
}

/// Parses a passive Xenta 2.4 GHz broadcast packet (`1D57:FA60` / `FA65`: Attack Shark X3/X6/X8/X11/V3/G3, Delux, Furycube).
pub fn parse_xenta_passive_frame(frame: &[u8]) -> Option<(u8, bool)> {
    if frame.len() < 6 {
        return None;
    }
    // Common Xenta status header: report ID 0x06 or 0x08 with battery % in byte 4 and charging bit/flag in byte 5.
    if !matches!(frame[0], 0x06 | 0x08 | 0x09) {
        return None;
    }
    let pct = frame[4] & 0x7F;
    if pct == 0 || pct > 100 {
        return None;
    }
    let charging = (frame[4] & 0x80) != 0 || frame[5] == 1;
    Some((pct, charging))
}

/// Parses a Rongyuan 2.4 GHz status reply (`0x3151`: Attack Shark R3/X82 PRO HE, AJAZZ AJ179, Akko, MonsGeek).
pub fn parse_rongyuan_reply(reply: &[u8]) -> Option<(u8, bool)> {
    if reply.len() < 6 {
        return None;
    }
    if reply[0] != 0x05 && reply[1] != 0x05 {
        return None;
    }
    let pct = reply[3];
    if pct == 0 || pct > 100 {
        return None;
    }
    let charging = reply.get(4).copied().unwrap_or(0) == 1;
    Some((pct, charging))
}

/// Polls Tier 2 community ecosystems (Corsair Bragi, HyperX, ASUS ROG, CompX, Rongyuan, Xenta, SONiX).
/// Keyboards are only queried when `allow_slow_keyboards` is true (every 5 minutes) to preserve keyboard battery life.
pub fn poll_oem_family_devices(
    transport: &dyn HidTransport,
    devices: &[HidDeviceInfo],
    allow_slow_keyboards: bool,
) -> Vec<PeripheralState> {
    let mut out = Vec::new();
    let mut seen_keys = Vec::new();

    for dev in devices {
        let key = (dev.vendor_id, dev.product_id);
        if seen_keys.contains(&key) {
            continue;
        }

        let state = match dev.vendor_id {
            VENDOR_CORSAIR if dev.usage_page == 0xFF42 => poll_corsair_bragi(transport, dev),
            VENDOR_COMPX_A | VENDOR_COMPX_B if dev.usage_page >= 0xFF00 => {
                poll_compx_mouse(transport, dev)
            }
            VENDOR_COMPX_BY if allow_slow_keyboards && dev.usage_page >= 0xFF00 => {
                poll_compx_keyboard(transport, dev)
            }
            VENDOR_XENTA
                if matches!(dev.product_id, 0xFA60 | 0xFA65) && dev.usage_page >= 0xFF00 =>
            {
                poll_xenta_passive(transport, dev)
            }
            VENDOR_RONGYUAN if dev.usage_page >= 0xFF00 => poll_rongyuan(transport, dev),
            VENDOR_SONIX
                if allow_slow_keyboards
                    && matches!(dev.product_id, 0xFEFE | 0xFDFD | 0xFEFC)
                    && dev.usage_page >= 0xFF00 =>
            {
                poll_sonix_keyboard(transport, dev)
            }
            VENDOR_ASUS_ROG if dev.usage_page >= 0xFF00 => poll_asus_rog(transport, dev),
            VENDOR_HYPERX_HP | VENDOR_HYPERX_KINGSTON if dev.usage_page >= 0xFF00 => {
                poll_hyperx(transport, dev)
            }
            _ => None,
        };

        if let Some(s) = state {
            seen_keys.push(key);
            out.push(s);
        }
    }

    out
}

fn poll_corsair_bragi(
    transport: &dyn HidTransport,
    dev: &HidDeviceInfo,
) -> Option<PeripheralState> {
    let mut handle = transport.open(&dev.path, true).ok()?;
    let mut req = [0u8; 64];
    req[0] = 0x02;
    req[1] = 0x09; // target: wireless device behind receiver (fallback 0x08 for wired)
    req[2] = 0x02; // get property
    req[3] = 0x0F; // battery level (tenths of %)
    let mut pct = None;
    for target in [0x09, 0x08] {
        req[1] = target;
        if handle.write_output(&req).is_err() {
            continue;
        }
        let mut resp = [0u8; 64];
        for _ in 0..3 {
            let Ok(n) = handle.read_input(&mut resp, Duration::from_millis(120)) else {
                break;
            };
            if let Some(p) = parse_corsair_bragi_battery(&resp[..n]) {
                pct = Some(p);
                break;
            }
        }
        if pct.is_some() {
            break;
        }
    }
    let percent = pct?;
    let name = dev
        .product_string
        .clone()
        .unwrap_or_else(|| format!("Corsair ({:04X})", dev.product_id));
    let kind = infer_kind_from_name(&name, PeripheralKind::Headset);
    Some(build_state(
        format!("corsair:{:04x}", dev.product_id),
        name,
        "corsair-bragi",
        kind,
        percent,
        false,
    ))
}

fn poll_compx_mouse(transport: &dyn HidTransport, dev: &HidDeviceInfo) -> Option<PeripheralState> {
    let mut handle = transport.open(&dev.path, true).ok()?;
    let mut req = [0u8; 17];
    req[0] = 0x08;
    req[1] = 0x04;
    let sum: u8 = req[..16].iter().fold(0u8, |a, &b| a.wrapping_add(b));
    req[16] = 0x55u8.wrapping_sub(sum);
    handle.send_feature_report(&req).ok()?;
    std::thread::sleep(Duration::from_millis(30));
    let mut resp = [0u8; 17];
    handle.get_feature_report(0x08, &mut resp).ok()?;
    let (pct, chg) = parse_compx_17byte_reply(&resp)?;
    if pct == 0 && !chg {
        return None;
    }
    let name = dev
        .product_string
        .clone()
        .unwrap_or_else(|| format!("CompX Mouse ({:04X})", dev.product_id));
    Some(build_state(
        format!("compx:{:04x}:{:04x}", dev.vendor_id, dev.product_id),
        name,
        "compx",
        PeripheralKind::Mouse,
        pct,
        chg,
    ))
}

fn poll_compx_keyboard(
    transport: &dyn HidTransport,
    dev: &HidDeviceInfo,
) -> Option<PeripheralState> {
    let mut handle = transport.open(&dev.path, true).ok()?;
    let mut req = [0u8; 17];
    req[0] = 0x08;
    req[1] = 0x04;
    req[16] = 0x49;
    handle.send_feature_report(&req).ok()?;
    std::thread::sleep(Duration::from_millis(40));
    let mut resp = [0u8; 17];
    handle.get_feature_report(0x08, &mut resp).ok()?;
    let (pct, chg) = parse_compx_17byte_reply(&resp)?;
    let name = dev
        .product_string
        .clone()
        .unwrap_or_else(|| format!("Wireless Keyboard ({:04X})", dev.product_id));
    Some(build_state(
        format!("compx-kbd:{:04x}:{:04x}", dev.vendor_id, dev.product_id),
        name,
        "compx-keyboard",
        PeripheralKind::Keyboard,
        pct,
        chg,
    ))
}

fn poll_xenta_passive(
    transport: &dyn HidTransport,
    dev: &HidDeviceInfo,
) -> Option<PeripheralState> {
    let mut handle = transport.open(&dev.path, true).ok()?;
    let mut buf = [0u8; 64];
    let n = handle
        .read_input(&mut buf, Duration::from_millis(120))
        .ok()?;
    let (pct, chg) = parse_xenta_passive_frame(&buf[..n])?;
    let name = dev
        .product_string
        .clone()
        .unwrap_or_else(|| "Xenta 2.4 GHz Mouse".to_string());
    Some(build_state(
        format!("xenta:{:04x}", dev.product_id),
        name,
        "xenta",
        PeripheralKind::Mouse,
        pct,
        chg,
    ))
}

fn poll_rongyuan(transport: &dyn HidTransport, dev: &HidDeviceInfo) -> Option<PeripheralState> {
    let mut handle = transport.open(&dev.path, true).ok()?;
    let mut req = [0u8; 65];
    req[0] = 0x00;
    req[1] = 0xF7;
    let _ = handle.write_output(&req);
    std::thread::sleep(Duration::from_millis(30));
    let mut resp = [0u8; 65];
    handle.get_feature_report(0x05, &mut resp).ok()?;
    let (pct, chg) = parse_rongyuan_reply(&resp)?;
    let name = dev
        .product_string
        .clone()
        .unwrap_or_else(|| format!("Rongyuan ({:04X})", dev.product_id));
    let kind = infer_kind_from_name(&name, PeripheralKind::Mouse);
    Some(build_state(
        format!("rongyuan:{:04x}", dev.product_id),
        name,
        "rongyuan",
        kind,
        pct,
        chg,
    ))
}

fn poll_sonix_keyboard(
    transport: &dyn HidTransport,
    dev: &HidDeviceInfo,
) -> Option<PeripheralState> {
    let mut handle = transport.open(&dev.path, true).ok()?;
    let mut req = [0u8; 65];
    req[0] = 0x04;
    req[1] = 0xF6;
    handle.send_feature_report(&req).ok()?;
    std::thread::sleep(Duration::from_millis(40));
    let mut resp = [0u8; 65];
    handle.get_feature_report(0x04, &mut resp).ok()?;
    let pct = resp.get(2).copied().filter(|&p| p > 0 && p <= 100)?;
    let name = dev
        .product_string
        .clone()
        .unwrap_or_else(|| format!("SONiX Keyboard ({:04X})", dev.product_id));
    Some(build_state(
        format!("sonix:{:04x}", dev.product_id),
        name,
        "sonix-keyboard",
        PeripheralKind::Keyboard,
        pct,
        false,
    ))
}

fn poll_asus_rog(transport: &dyn HidTransport, dev: &HidDeviceInfo) -> Option<PeripheralState> {
    let mut handle = transport.open(&dev.path, true).ok()?;
    let mut req = [0u8; 65];
    req[0] = 0x00;
    req[1] = 0x12;
    req[2] = 0x07;
    handle.write_output(&req).ok()?;
    let mut resp = [0u8; 65];
    let n = handle
        .read_input(&mut resp, Duration::from_millis(150))
        .ok()?;
    if n < 6 {
        return None;
    }
    let slice = if resp[0] == 0x00 {
        &resp[1..n]
    } else {
        &resp[..n]
    };
    if slice.first() != Some(&0x12) {
        return None;
    }
    let pct = slice.get(4).copied().filter(|&p| p > 0 && p <= 100)?;
    let chg = slice.get(3).copied().unwrap_or(0) == 1;
    let name = dev
        .product_string
        .clone()
        .unwrap_or_else(|| format!("ASUS ROG ({:04X})", dev.product_id));
    let kind = infer_kind_from_name(&name, PeripheralKind::Mouse);
    Some(build_state(
        format!("asus-rog:{:04x}", dev.product_id),
        name,
        "asus-rog",
        kind,
        pct,
        chg,
    ))
}

fn poll_hyperx(transport: &dyn HidTransport, dev: &HidDeviceInfo) -> Option<PeripheralState> {
    let mut handle = transport.open(&dev.path, true).ok()?;
    let mut req = [0u8; 65];
    req[0] = 0x00;
    req[1] = 0x66;
    req[2] = 0x89;
    handle.write_output(&req).ok()?;
    let mut resp = [0u8; 65];
    let n = handle
        .read_input(&mut resp, Duration::from_millis(180))
        .ok()?;
    if n < 8 {
        return None;
    }
    let pct = resp.get(7).copied().filter(|&p| p > 0 && p <= 100)?;
    let name = dev
        .product_string
        .clone()
        .unwrap_or_else(|| format!("HyperX ({:04X})", dev.product_id));
    let kind = infer_kind_from_name(&name, PeripheralKind::Headset);
    Some(build_state(
        format!("hyperx:{:04x}", dev.product_id),
        name,
        "hyperx",
        kind,
        pct,
        false,
    ))
}

fn infer_kind_from_name(name: &str, default_kind: PeripheralKind) -> PeripheralKind {
    let lower = name.to_ascii_lowercase();
    if lower.contains("keyboard")
        || lower.contains("azoth")
        || lower.contains("falchion")
        || lower.contains("scope")
        || lower.contains("k57")
        || lower.contains("k65")
        || lower.contains("k70")
        || lower.contains("k100")
        || lower.contains("x82")
    {
        PeripheralKind::Keyboard
    } else if lower.contains("mouse")
        || lower.contains("haste")
        || lower.contains("harpe")
        || lower.contains("keris")
        || lower.contains("gladius")
        || lower.contains("dark core")
        || lower.contains("scimitar")
        || lower.contains("sabre")
    {
        PeripheralKind::Mouse
    } else if lower.contains("headset")
        || lower.contains("cloud")
        || lower.contains("hs80")
        || lower.contains("virtuoso")
        || lower.contains("void")
        || lower.contains("pelta")
        || lower.contains("delta")
    {
        PeripheralKind::Headset
    } else {
        default_kind
    }
}

fn build_state(
    id: String,
    default_name: String,
    driver_id: &str,
    kind: PeripheralKind,
    percent: u8,
    charging: bool,
) -> PeripheralState {
    let status = if charging {
        DeviceStatus::Charging
    } else if percent == 100 {
        DeviceStatus::Full
    } else {
        DeviceStatus::Online
    };
    PeripheralState {
        id,
        default_name,
        driver_id: driver_id.to_string(),
        kind,
        connection: ConnectionKind::Dongle24Ghz,
        status,
        capabilities: PeripheralCapabilities::BATTERY | PeripheralCapabilities::CHARGING,
        battery: Some(BatteryState::live(percent, charging)),
        dpi: None,
        updated_at: Utc::now(),
    }
}
