use chrono::Utc;
use rusty_engine_core::peripherals::{
    BatteryState, ConnectionKind, DeviceStatus, PeripheralCapabilities, PeripheralKind,
    PeripheralState,
};

use crate::hid_transport::{HidDeviceInfo, HidTransport};

/// Classifies a Bluetooth or generic HID peripheral into Headset / Earbuds / Keyboard / Mouse / Controller.
pub fn classify_bluetooth_device_kind(name: &str) -> PeripheralKind {
    let lower = name.to_ascii_lowercase();
    if lower.contains("airpods")
        || lower.contains("buds")
        || lower.contains("earbud")
        || lower.contains("wf-")
        || lower.contains("nothing ear")
    {
        PeripheralKind::Earbuds
    } else if lower.contains("keyboard")
        || lower.contains("keychron")
        || lower.contains("nuphy")
        || lower.contains("mx keys")
        || lower.contains("magic keyboard")
        || lower.contains("anne pro")
        || lower.contains("zmk")
        || lower.contains("aula")
        || lower.contains("epomaker")
    {
        PeripheralKind::Keyboard
    } else if lower.contains("mouse")
        || lower.contains("mx master")
        || lower.contains("mx anywhere")
        || lower.contains("mx vertical")
        || lower.contains("mx ergo")
        || lower.contains("trackpad")
        || lower.contains("superlight")
    {
        PeripheralKind::Mouse
    } else if lower.contains("controller")
        || lower.contains("xbox")
        || lower.contains("dualsense")
        || lower.contains("dualshock")
        || lower.contains("joy-con")
        || lower.contains("pro controller")
        || lower.contains("8bitdo")
        || lower.contains("gamesir")
        || lower.contains("gamepad")
    {
        PeripheralKind::Controller
    } else if lower.contains("headset")
        || lower.contains("headphone")
        || lower.contains("wh-")
        || lower.contains("arctis")
        || lower.contains("bose")
        || lower.contains("sennheiser")
        || lower.contains("jbl")
        || lower.contains("jabra")
        || lower.contains("sony")
        || lower.contains("beats")
        || lower.contains("audio")
    {
        PeripheralKind::Headset
    } else {
        PeripheralKind::Other
    }
}

/// Polls standard USB HID Battery Strength / Battery System collections (Usage Page 0x85 / 0x06).
pub fn poll_standard_hid_battery(
    transport: &dyn HidTransport,
    devices: &[HidDeviceInfo],
    claimed_vid_pids: &[(u16, u16)],
) -> Vec<PeripheralState> {
    let mut out = Vec::new();
    let mut seen = Vec::new();

    for dev in devices {
        let vp = (dev.vendor_id, dev.product_id);
        if claimed_vid_pids.contains(&vp) || seen.contains(&vp) {
            continue;
        }
        // Standard HID Battery System (0x85) or Generic Device Controls Battery Strength (0x06:0x20)
        let is_std_battery =
            dev.usage_page == 0x0085 || (dev.usage_page == 0x0006 && dev.usage == 0x0020);
        if !is_std_battery || dev.feature_report_len < 2 {
            continue;
        }

        let Ok(mut handle) = transport.open(&dev.path, false) else {
            continue;
        };
        let mut buf = vec![0u8; dev.feature_report_len.max(4)];
        if handle.get_feature_report(0x00, &mut buf).is_err() {
            continue;
        }
        let pct = buf[1];
        if pct == 0 || pct > 100 {
            continue;
        }

        seen.push(vp);
        let name = dev.product_string.clone().unwrap_or_else(|| {
            format!("HID Device ({:04X}:{:04X})", dev.vendor_id, dev.product_id)
        });
        let kind = classify_bluetooth_device_kind(&name);
        out.push(PeripheralState {
            id: format!("std-hid:{:04x}:{:04x}", dev.vendor_id, dev.product_id),
            default_name: name,
            driver_id: "standard-hid".to_string(),
            kind,
            connection: ConnectionKind::Dongle24Ghz,
            status: if pct == 100 {
                DeviceStatus::Full
            } else {
                DeviceStatus::Online
            },
            capabilities: PeripheralCapabilities::BATTERY,
            battery: Some(BatteryState::live(pct, false)),
            dpi: None,
            updated_at: Utc::now(),
        });
    }

    out
}

/// Polls connected Windows Bluetooth devices (headsets, earbuds, keyboards, mice, controllers)
/// using Windows PnP `DEVPKEY_Bluetooth_Battery` while strictly filtering out disconnected stale entries.
#[cfg(windows)]
pub fn poll_windows_bluetooth_pnp() -> Vec<PeripheralState> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        DIGCF_ALLCLASSES, DIGCF_PRESENT, SP_DEVINFO_DATA, SetupDiDestroyDeviceInfoList,
        SetupDiEnumDeviceInfo, SetupDiGetClassDevsW, SetupDiGetDevicePropertyW,
    };
    use windows::Win32::Devices::Properties::{
        DEVPKEY_Device_FriendlyName, DEVPKEY_Device_InstanceId, DEVPROPKEY, DEVPROPTYPE,
    };
    use windows::core::{GUID, PCWSTR};

    // DEVPKEY_Bluetooth_Battery = {104EA319-6EE2-4701-BD47-8DDBF425BBE5}, pid 2 (BYTE 0..100)
    const DEVPKEY_BLUETOOTH_BATTERY: DEVPROPKEY = DEVPROPKEY {
        fmtid: GUID::from_u128(0x104EA319_6EE2_4701_BD47_8DDBF425BBE5),
        pid: 2,
    };
    // DEVPKEY_Device_IsConnected = {83DA6326-97A6-4088-9453-A1923F573B29}, pid 15 (DEVPROP_BOOLEAN)
    const DEVPKEY_DEVICE_IS_CONNECTED: DEVPROPKEY = DEVPROPKEY {
        fmtid: GUID::from_u128(0x83DA6326_97A6_4088_9453_A1923F573B29),
        pid: 15,
    };

    let mut out = Vec::new();
    let mut seen_names = Vec::new();

    unsafe {
        let Ok(dev_info) =
            SetupDiGetClassDevsW(None, PCWSTR::null(), None, DIGCF_ALLCLASSES | DIGCF_PRESENT)
        else {
            return out;
        };

        let mut idx = 0u32;
        loop {
            let mut data = SP_DEVINFO_DATA {
                cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInfo(dev_info, idx, &mut data).is_err() {
                break;
            }
            idx += 1;

            // 1. Read DEVPKEY_Bluetooth_Battery first (cheap filter: only BT battery-bearing nodes have it)
            let mut prop_type = DEVPROPTYPE::default();
            let mut bat_val = [0u8; 4];
            let mut req = 0u32;
            if SetupDiGetDevicePropertyW(
                dev_info,
                &data,
                &DEVPKEY_BLUETOOTH_BATTERY,
                &mut prop_type,
                Some(&mut bat_val),
                Some(&mut req),
                0,
            )
            .is_err()
            {
                continue;
            }
            let percent = bat_val[0];
            if percent > 100 {
                continue;
            }

            // 2. Verify device is actively connected (fail closed so stale Windows BT cache is never shown!)
            let mut conn_buf = [0u8; 4];
            let is_connected = SetupDiGetDevicePropertyW(
                dev_info,
                &data,
                &DEVPKEY_DEVICE_IS_CONNECTED,
                &mut prop_type,
                Some(&mut conn_buf),
                Some(&mut req),
                0,
            )
            .is_ok()
                && conn_buf[0] != 0;
            if !is_connected {
                continue;
            }

            // 3. Read FriendlyName & InstanceId
            let mut name_buf = [0u16; 256];
            let name_bytes = std::slice::from_raw_parts_mut(
                name_buf.as_mut_ptr().cast::<u8>(),
                name_buf.len() * 2,
            );
            let name = if SetupDiGetDevicePropertyW(
                dev_info,
                &data,
                &DEVPKEY_Device_FriendlyName,
                &mut prop_type,
                Some(name_bytes),
                Some(&mut req),
                0,
            )
            .is_ok()
            {
                let len = name_buf
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(name_buf.len());
                OsString::from_wide(&name_buf[..len])
                    .to_string_lossy()
                    .trim()
                    .to_string()
            } else {
                continue;
            };

            if name.is_empty() || seen_names.contains(&name) {
                continue;
            }

            let mut inst_buf = [0u16; 256];
            let inst_bytes = std::slice::from_raw_parts_mut(
                inst_buf.as_mut_ptr().cast::<u8>(),
                inst_buf.len() * 2,
            );
            let inst_id = if SetupDiGetDevicePropertyW(
                dev_info,
                &data,
                &DEVPKEY_Device_InstanceId,
                &mut prop_type,
                Some(inst_bytes),
                Some(&mut req),
                0,
            )
            .is_ok()
            {
                let len = inst_buf
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(inst_buf.len());
                OsString::from_wide(&inst_buf[..len])
                    .to_string_lossy()
                    .to_ascii_lowercase()
            } else {
                name.to_ascii_lowercase()
            };

            seen_names.push(name.clone());
            let kind = classify_bluetooth_device_kind(&name);
            let connection = if inst_id.contains("bthenum") {
                ConnectionKind::BluetoothClassic
            } else {
                ConnectionKind::BluetoothLe
            };

            out.push(PeripheralState {
                id: format!("bt:{}", sanitize_id(&name)),
                default_name: name,
                driver_id: "windows-bluetooth".to_string(),
                kind,
                connection,
                status: if percent == 100 {
                    DeviceStatus::Full
                } else {
                    DeviceStatus::Online
                },
                capabilities: PeripheralCapabilities::BATTERY,
                battery: Some(BatteryState::live(percent, false)),
                dpi: None,
                updated_at: Utc::now(),
            });
        }

        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }

    out
}

#[cfg(not(windows))]
pub fn poll_windows_bluetooth_pnp() -> Vec<PeripheralState> {
    Vec::new()
}

/// Polls Bluetooth LE GATT Battery Service (UUID 0x180F / Characteristic 0x2A19) for BLE keyboards
/// (including ZMK split keyboards with multiple Battery Service instances), BLE mice, and BLE gamepads.
/// Explicitly closes all GATT service and device handles immediately after reading to prevent BLE radio battery drain.
#[cfg(windows)]
pub fn poll_windows_ble_gatt_battery(existing_names: &[String]) -> Vec<PeripheralState> {
    use rusty_engine_core::peripherals::BatteryPart;
    use windows::Devices::Bluetooth::GenericAttributeProfile::{
        GattCharacteristicUuids, GattCommunicationStatus, GattServiceUuids,
    };
    use windows::Devices::Bluetooth::{
        BluetoothCacheMode, BluetoothConnectionStatus, BluetoothLEDevice,
    };
    use windows::Devices::Enumeration::DeviceInformation;
    use windows::Storage::Streams::DataReader;

    let mut out = Vec::new();
    let Ok(selector) = BluetoothLEDevice::GetDeviceSelectorFromConnectionStatus(
        BluetoothConnectionStatus::Connected,
    ) else {
        return out;
    };
    let Ok(op) = DeviceInformation::FindAllAsyncAqsFilter(&selector) else {
        return out;
    };
    let Ok(devices) = op.get() else {
        return out;
    };

    let Ok(bas_uuid) = GattServiceUuids::Battery() else {
        return out;
    };
    let Ok(level_uuid) = GattCharacteristicUuids::BatteryLevel() else {
        return out;
    };

    for info in devices {
        let Ok(name_h) = info.Name() else {
            continue;
        };
        let name = name_h.to_string_lossy().trim().to_string();
        if name.is_empty() || existing_names.iter().any(|e| e.eq_ignore_ascii_case(&name)) {
            continue;
        }
        let Ok(dev_id) = info.Id() else {
            continue;
        };
        let Ok(le_dev) = BluetoothLEDevice::FromIdAsync(&dev_id).and_then(|o| o.get()) else {
            continue;
        };

        let mut levels = Vec::new();
        if let Ok(svc_res) = le_dev
            .GetGattServicesForUuidWithCacheModeAsync(bas_uuid, BluetoothCacheMode::Uncached)
            .and_then(|o| o.get())
            && svc_res.Status().ok() == Some(GattCommunicationStatus::Success)
            && let Ok(services) = svc_res.Services()
        {
            for svc in services {
                if let Ok(chars_res) = svc
                    .GetCharacteristicsForUuidWithCacheModeAsync(
                        level_uuid,
                        BluetoothCacheMode::Uncached,
                    )
                    .and_then(|o| o.get())
                    && let Ok(chars) = chars_res.Characteristics()
                {
                    for ch in chars {
                        if let Ok(val_res) = ch
                            .ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached)
                            .and_then(|o| o.get())
                            && val_res.Status().ok() == Some(GattCommunicationStatus::Success)
                            && let Ok(buf) = val_res.Value()
                            && let Ok(reader) = DataReader::FromBuffer(&buf)
                            && let Ok(byte) = reader.ReadByte()
                            && byte <= 100
                        {
                            levels.push(byte);
                        }
                    }
                }
                // Release GATT service handle immediately so the BLE peripheral can return to low-power mode.
                let _ = svc.Close();
            }
        }
        // Release BluetoothLEDevice reference immediately.
        let _ = le_dev.Close();

        if levels.is_empty() {
            continue;
        }

        let kind = classify_bluetooth_device_kind(&name);
        let mut caps = PeripheralCapabilities::BATTERY;
        let (percent, parts) = if levels.len() >= 2 {
            caps |= PeripheralCapabilities::SPLIT_BATTERY;
            let parts = levels
                .iter()
                .enumerate()
                .map(|(i, &p)| BatteryPart {
                    label: match i {
                        0 => "L".to_string(),
                        1 => "R".to_string(),
                        _ => format!("#{}", i + 1),
                    },
                    percent: p,
                    is_charging: false,
                })
                .collect();
            (levels.iter().copied().min(), parts)
        } else {
            (Some(levels[0]), Vec::new())
        };

        out.push(PeripheralState {
            id: format!("ble:{}", sanitize_id(&name)),
            default_name: name,
            driver_id: "windows-ble-bas".to_string(),
            kind,
            connection: ConnectionKind::BluetoothLe,
            status: if percent == Some(100) {
                DeviceStatus::Full
            } else {
                DeviceStatus::Online
            },
            capabilities: caps,
            battery: Some(BatteryState {
                percent,
                raw_percent: percent,
                is_charging: false,
                is_full: percent == Some(100),
                is_cached: false,
                parts,
            }),
            dpi: None,
            updated_at: Utc::now(),
        });
    }

    out
}

#[cfg(not(windows))]
pub fn poll_windows_ble_gatt_battery(_existing_names: &[String]) -> Vec<PeripheralState> {
    Vec::new()
}

#[cfg(windows)]
fn sanitize_id(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect()
}
