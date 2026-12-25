//! Optional zero-overhead reader for HWiNFO64 Shared Memory (`Global\HWiNFO_SENS_SM2`).
//! Gives access to every motherboard, SuperIO fan, and CPU sensor when HWiNFO Shared Memory is active.

use rusty_engine_core::models::SensorInfo;

#[derive(Debug, Default)]
pub struct HwinfoSnapshot {
    pub cpu_temp_c: Option<f32>,
    pub cpu_power_watts: Option<f32>,
    pub motherboard_temp_c: Option<f32>,
    pub primary_fan_rpm: Option<f32>,
    pub sensors: Vec<SensorInfo>,
}

#[cfg(windows)]
pub fn read_hwinfo_shared_memory() -> Option<HwinfoSnapshot> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Memory::{
        FILE_MAP_READ, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile,
    };
    use windows::core::PCWSTR;

    #[repr(C, packed)]
    struct HwinfoHeader {
        signature: u32, // 'HWiS' = 0x5369_5748
        version: u32,
        revision: u32,
        poll_time: i64,
        offset_sensor_section: u32,
        size_sensor_element: u32,
        num_sensor_elements: u32,
        offset_reading_section: u32,
        size_reading_element: u32,
        num_reading_elements: u32,
    }

    #[repr(C, packed)]
    struct HwinfoSensorElem {
        sensor_id: u32,
        sensor_inst: u32,
        name_orig: [u8; 128],
        name_user: [u8; 128],
    }

    #[repr(C, packed)]
    struct HwinfoReadingElem {
        reading_type: u32, // 1=Temp, 2=Volt, 3=Fan, 4=Current, 5=Power, 6=Clock, 7=Usage, 8=Other
        sensor_index: u32,
        reading_id: u32,
        label_orig: [u8; 128],
        label_user: [u8; 128],
        unit: [u8; 16],
        value: f64,
        value_min: f64,
        value_max: f64,
        value_avg: f64,
    }

    let name: Vec<u16> = "Global\\HWiNFO_SENS_SM2\0".encode_utf16().collect();
    unsafe {
        let handle = OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(name.as_ptr())).ok()?;
        let view = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 0);
        if view.Value.is_null() {
            let _ = CloseHandle(handle);
            return None;
        }

        let base = view.Value as *const u8;
        let hdr = &*(base.cast::<HwinfoHeader>());
        let sig = hdr.signature;
        if sig != 0x5369_5748 {
            let _ = UnmapViewOfFile(view);
            let _ = CloseHandle(handle);
            return None;
        }

        let num_sensors = hdr.num_sensor_elements as usize;
        let sensor_off = hdr.offset_sensor_section as usize;
        let sensor_sz = hdr.size_sensor_element as usize;
        let num_readings = hdr.num_reading_elements as usize;
        let reading_off = hdr.offset_reading_section as usize;
        let reading_sz = hdr.size_reading_element as usize;

        let mut sensor_names = Vec::with_capacity(num_sensors);
        for i in 0..num_sensors {
            let ptr = base
                .add(sensor_off + i * sensor_sz)
                .cast::<HwinfoSensorElem>();
            let s_name = c_bytes_to_string(&(*ptr).name_user);
            sensor_names.push(s_name);
        }

        let mut out = HwinfoSnapshot::default();
        for i in 0..num_readings {
            let ptr = base
                .add(reading_off + i * reading_sz)
                .cast::<HwinfoReadingElem>();
            let r_type = (*ptr).reading_type;
            let s_idx = (*ptr).sensor_index as usize;
            let r_id = (*ptr).reading_id;
            let label = c_bytes_to_string(&(*ptr).label_user);
            let unit = c_bytes_to_string(&(*ptr).unit);
            let val = (*ptr).value as f32;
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

            let lower = label.to_ascii_lowercase();
            if r_type == 1 && val > 1.0 && val < 130.0 {
                if out.cpu_temp_c.is_none()
                    && (lower.contains("tctl/tdie") || lower.contains("cpu package"))
                {
                    out.cpu_temp_c = Some(val);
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

        let _ = UnmapViewOfFile(view);
        let _ = CloseHandle(handle);
        Some(out)
    }
}

#[cfg(windows)]
fn c_bytes_to_string(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim().to_string()
}

#[cfg(not(windows))]
pub fn read_hwinfo_shared_memory() -> Option<HwinfoSnapshot> {
    None
}
