//! Optional zero-overhead reader for HWiNFO64 Shared Memory (`Global\HWiNFO_SENS_SM2`).
//! Gives access to every motherboard, SuperIO fan, and CPU sensor when HWiNFO Shared Memory is active.

use rusty_engine_core::models::SensorInfo;

#[derive(Debug, Default)]
pub struct HwinfoSnapshot {
    pub cpu_temp_c: Option<f32>,
    pub cpu_power_watts: Option<f32>,
    pub motherboard_temp_c: Option<f32>,
    pub gpu_hot_spot_temp_c: Option<f32>,
    pub primary_fan_rpm: Option<f32>,
    pub sensors: Vec<SensorInfo>,
}

const HWINFO_SIGNATURE: u32 = 0x5369_5748; // 'HWiS'
const HEADER_SIZE: usize = 44;
const MIN_SENSOR_SIZE: usize = 264; // 4 + 4 + 128 + 128
const MIN_READING_SIZE: usize = 316; // 4 + 4 + 4 + 128 + 128 + 16 + 32
const MAX_SENSORS: usize = 4096;
const MAX_READINGS: usize = 32_768;

/// Pure, bounds-checked parser for a local snapshot of HWiNFO64 Shared Memory bytes.
/// Safe against truncated buffers, integer overflows, and Windows-1252 degree symbols (`°C`).
pub fn parse_hwinfo_shm_bytes(buf: &[u8]) -> Option<HwinfoSnapshot> {
    if buf.len() < HEADER_SIZE {
        return None;
    }

    let sig = read_u32_le(buf, 0)?;
    if sig != HWINFO_SIGNATURE {
        return None;
    }

    let sensor_off = read_u32_le(buf, 20)? as usize;
    let sensor_sz = read_u32_le(buf, 24)? as usize;
    let num_sensors = (read_u32_le(buf, 28)? as usize).min(MAX_SENSORS);
    let reading_off = read_u32_le(buf, 32)? as usize;
    let reading_sz = read_u32_le(buf, 36)? as usize;
    let num_readings = (read_u32_le(buf, 40)? as usize).min(MAX_READINGS);

    if sensor_sz < MIN_SENSOR_SIZE || reading_sz < MIN_READING_SIZE {
        return None;
    }

    let sensors_end = num_sensors
        .checked_mul(sensor_sz)
        .and_then(|n| sensor_off.checked_add(n))?;
    let readings_end = num_readings
        .checked_mul(reading_sz)
        .and_then(|n| reading_off.checked_add(n))?;
    if sensors_end > buf.len() || readings_end > buf.len() {
        return None;
    }

    let mut sensor_names = Vec::with_capacity(num_sensors);
    for i in 0..num_sensors {
        let base = sensor_off + i * sensor_sz;
        let name_orig = decode_cp1252_cstr(&buf[base + 8..base + 136]);
        let name_user = decode_cp1252_cstr(&buf[base + 136..base + 264]);
        sensor_names.push(if name_user.is_empty() {
            name_orig
        } else {
            name_user
        });
    }

    let mut out = HwinfoSnapshot::default();
    for i in 0..num_readings {
        let base = reading_off + i * reading_sz;
        let r_type = read_u32_le(buf, base)?;
        let s_idx = read_u32_le(buf, base + 4)? as usize;
        let r_id = read_u32_le(buf, base + 8)?;
        let label_orig = decode_cp1252_cstr(&buf[base + 12..base + 140]);
        let label_user = decode_cp1252_cstr(&buf[base + 140..base + 268]);
        // HWiNFO64 translates the user label, while the original one is always English.
        let lower = format!("{label_orig}\n{label_user}").to_ascii_lowercase();
        let label = if label_user.is_empty() {
            label_orig
        } else {
            label_user
        };
        let unit = decode_cp1252_cstr(&buf[base + 268..base + 284]);
        let val_f64 = read_f64_le(buf, base + 284)?;
        if !val_f64.is_finite() {
            continue;
        }
        let val = val_f64 as f32;
        let hw_name = sensor_names
            .get(s_idx)
            .cloned()
            .unwrap_or_else(|| "HWiNFO".to_string());

        let sensor_type = match r_type {
            1 => "Temperature",
            2 => "Voltage",
            3 => "Fan",
            4 => "Current",
            5 => "Power",
            6 => "Clock",
            7 => "Load",
            _ => "Other",
        };

        if r_type == 1 && val > 1.0 && val < 130.0 {
            if out.cpu_temp_c.is_none()
                && (lower.contains("tctl/tdie") || lower.contains("cpu package"))
            {
                out.cpu_temp_c = Some(val);
            } else if out.gpu_hot_spot_temp_c.is_none()
                && (lower.contains("hot spot") || lower.contains("hotspot"))
            {
                out.gpu_hot_spot_temp_c = Some(val);
            } else if out.motherboard_temp_c.is_none()
                && (lower.contains("motherboard") || lower.contains("system"))
            {
                out.motherboard_temp_c = Some(val);
            }
        } else if r_type == 5
            && out.cpu_power_watts.is_none()
            && (lower.contains("cpu package power") || lower.contains("package power"))
        {
            out.cpu_power_watts = Some(val);
        } else if r_type == 3
            && val > 50.0
            && (out.primary_fan_rpm.is_none() || lower.contains("cpu"))
        {
            out.primary_fan_rpm = Some(val);
        }

        out.sensors.push(SensorInfo {
            identifier: format!("/hwinfo/{s_idx}/{r_id}"),
            hardware_name: hw_name,
            hardware_type: "HWiNFO".to_string(),
            sensor_name: label,
            sensor_type: sensor_type.to_string(),
            value: Some(val),
            unit,
        });
    }

    Some(out)
}

fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = buf.get(off..off.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn read_f64_le(buf: &[u8], off: usize) -> Option<f64> {
    let bytes: [u8; 8] = buf.get(off..off.checked_add(8)?)?.try_into().ok()?;
    Some(f64::from_le_bytes(bytes))
}

/// Decodes a NUL-terminated Windows-1252 / Latin-1 string (preserving `°` = `0xB0`, `µ` = `0xB5`).
fn decode_cp1252_cstr(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let slice = &buf[..end];
    if let Ok(utf8) = std::str::from_utf8(slice) {
        return utf8.trim().to_string();
    }
    let mut out = String::with_capacity(slice.len());
    for &b in slice {
        let ch = match b {
            0x80 => '€',
            0x85 => '…',
            0x91 => '‘',
            0x92 => '’',
            0x93 => '“',
            0x94 => '”',
            0x95 => '•',
            0x96 => '–',
            0x97 => '—',
            _ => char::from(b),
        };
        out.push(ch);
    }
    out.trim().to_string()
}

#[cfg(windows)]
pub fn read_hwinfo_shared_memory() -> Option<HwinfoSnapshot> {
    use windows::Win32::Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows::Win32::System::Memory::{
        FILE_MAP_READ, MEMORY_BASIC_INFORMATION, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile,
        VirtualQuery,
    };
    use windows::Win32::System::Threading::{OpenMutexW, ReleaseMutex, WaitForSingleObject};
    use windows::core::PCWSTR;

    const SYNCHRONIZE_RIGHT: u32 = 0x0010_0000;
    const MAX_SHM_COPY_BYTES: usize = 32 * 1024 * 1024;

    let shm_name: Vec<u16> = "Global\\HWiNFO_SENS_SM2\0".encode_utf16().collect();
    let mutex_name: Vec<u16> = "Global\\HWiNFO_SM2_MUTEX\0".encode_utf16().collect();

    unsafe {
        let handle = OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(shm_name.as_ptr())).ok()?;
        let view = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 0);
        if view.Value.is_null() {
            let _ = CloseHandle(handle);
            return None;
        }

        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        let queried = VirtualQuery(
            Some(view.Value),
            &mut mbi,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        );
        let region_size = if queried == 0 {
            0
        } else {
            mbi.RegionSize.min(MAX_SHM_COPY_BYTES)
        };

        let mut local_copy = Vec::new();
        if region_size >= HEADER_SIZE {
            // Acquire HWiNFO64's SM2 mutex when available to avoid torn reads during updates.
            let mutex = OpenMutexW(
                windows::Win32::System::Threading::SYNCHRONIZATION_ACCESS_RIGHTS(SYNCHRONIZE_RIGHT),
                false,
                PCWSTR(mutex_name.as_ptr()),
            )
            .ok();
            let locked = if let Some(m) = mutex {
                let w = WaitForSingleObject(m, 25);
                w == WAIT_OBJECT_0 || w == WAIT_ABANDONED
            } else {
                true // older HWiNFO versions may not expose the mutex
            };

            if locked {
                let slice = std::slice::from_raw_parts(view.Value as *const u8, region_size);
                local_copy.extend_from_slice(slice);
                if let Some(m) = mutex {
                    let _ = ReleaseMutex(m);
                }
            }
            if let Some(m) = mutex {
                let _ = CloseHandle(m);
            }
        }

        let _ = UnmapViewOfFile(view);
        let _ = CloseHandle(handle);

        parse_hwinfo_shm_bytes(&local_copy)
    }
}

#[cfg(not(windows))]
pub fn read_hwinfo_shared_memory() -> Option<HwinfoSnapshot> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_cstr(dst: &mut [u8], bytes: &[u8]) {
        let n = bytes.len().min(dst.len().saturating_sub(1));
        dst[..n].copy_from_slice(&bytes[..n]);
        dst[n] = 0;
    }

    /// One sensor with one temperature reading.
    fn buffer(sensor: &[u8], label: &[u8], value: f64) -> Vec<u8> {
        let sensor_off = HEADER_SIZE;
        let reading_off = sensor_off + MIN_SENSOR_SIZE;
        let total = reading_off + MIN_READING_SIZE;
        let mut buf = vec![0u8; total];

        buf[0..4].copy_from_slice(&HWINFO_SIGNATURE.to_le_bytes());
        buf[20..24].copy_from_slice(&(sensor_off as u32).to_le_bytes());
        buf[24..28].copy_from_slice(&(MIN_SENSOR_SIZE as u32).to_le_bytes());
        buf[28..32].copy_from_slice(&1u32.to_le_bytes());
        buf[32..36].copy_from_slice(&(reading_off as u32).to_le_bytes());
        buf[36..40].copy_from_slice(&(MIN_READING_SIZE as u32).to_le_bytes());
        buf[40..44].copy_from_slice(&1u32.to_le_bytes());

        write_cstr(&mut buf[sensor_off + 136..sensor_off + 264], sensor);

        buf[reading_off..reading_off + 4].copy_from_slice(&1u32.to_le_bytes()); // Temp
        buf[reading_off + 4..reading_off + 8].copy_from_slice(&0u32.to_le_bytes());
        buf[reading_off + 8..reading_off + 12].copy_from_slice(&42u32.to_le_bytes());
        write_cstr(&mut buf[reading_off + 140..reading_off + 268], label);
        // Windows-1252 degree sign 0xB0 + 'C'
        write_cstr(
            &mut buf[reading_off + 268..reading_off + 284],
            &[0xB0, b'C'],
        );
        buf[reading_off + 284..reading_off + 292].copy_from_slice(&value.to_le_bytes());
        buf
    }

    #[test]
    fn gpu_hot_spot_is_not_mistaken_for_another_temperature() {
        let buf = buffer(b"GPU [#0]", b"GPU Hot Spot Temperature", 61.0);
        let snap = parse_hwinfo_shm_bytes(&buf).expect("valid snapshot");
        assert_eq!(snap.gpu_hot_spot_temp_c, Some(61.0));
        assert_eq!(snap.cpu_temp_c, None);
        assert_eq!(snap.motherboard_temp_c, None);
    }

    #[test]
    fn parses_valid_hwinfo_buffer_and_cp1252_degree_unit() {
        let buf = buffer(b"AMD Ryzen 5 9600X", b"CPU (Tctl/Tdie)", 56.5);
        let snap = parse_hwinfo_shm_bytes(&buf).expect("valid snapshot");
        assert_eq!(snap.cpu_temp_c, Some(56.5));
        assert_eq!(snap.sensors.len(), 1);
        assert_eq!(snap.sensors[0].unit, "°C");
        assert_eq!(snap.sensors[0].hardware_name, "AMD Ryzen 5 9600X");
    }

    #[test]
    fn rejects_overflow_and_truncated_hwinfo_buffers() {
        assert!(parse_hwinfo_shm_bytes(&[0u8; 10]).is_none());

        let mut bad = vec![0u8; 128];
        bad[0..4].copy_from_slice(&HWINFO_SIGNATURE.to_le_bytes());
        bad[20..24].copy_from_slice(&u32::MAX.to_le_bytes());
        bad[24..28].copy_from_slice(&(MIN_SENSOR_SIZE as u32).to_le_bytes());
        bad[28..32].copy_from_slice(&100u32.to_le_bytes());
        bad[32..36].copy_from_slice(&64u32.to_le_bytes());
        bad[36..40].copy_from_slice(&(MIN_READING_SIZE as u32).to_le_bytes());
        bad[40..44].copy_from_slice(&1u32.to_le_bytes());
        assert!(parse_hwinfo_shm_bytes(&bad).is_none());
    }

    #[test]
    fn sensors_are_found_when_hwinfo_runs_in_another_language() {
        let mut buf = buffer(b"CPU [#0]", "ЦП Весь".as_bytes(), 37.0);
        let original = buf.len() - MIN_READING_SIZE + 12;
        write_cstr(&mut buf[original..original + 128], b"CPU Package");
        let snap = parse_hwinfo_shm_bytes(&buf).expect("valid snapshot");
        assert_eq!(snap.cpu_temp_c, Some(37.0));
        assert_eq!(snap.sensors[0].sensor_name, "ЦП Весь");
    }
}
