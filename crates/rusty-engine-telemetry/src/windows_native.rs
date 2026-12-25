//! Native Windows user-mode queries (no admin rights required):
//! - Laptop battery status (`GetSystemPowerStatus`)
//! - NVMe / SATA drive temperature via `IOCTL_STORAGE_QUERY_PROPERTY`

#[cfg(windows)]
pub fn read_laptop_battery_percent() -> Option<f32> {
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

    let mut status = SYSTEM_POWER_STATUS::default();
    unsafe {
        if GetSystemPowerStatus(&mut status).is_ok()
            && status.BatteryFlag != 128 // no system battery
            && status.BatteryLifePercent <= 100
        {
            return Some(f32::from(status.BatteryLifePercent));
        }
    }
    None
}

#[cfg(not(windows))]
pub fn read_laptop_battery_percent() -> Option<f32> {
    None
}

/// Reads temperature (°C) from PhysicalDrive0 (NVMe / SATA) via Windows `StorageDeviceTemperatureProperty`.
#[cfg(windows)]
pub fn read_primary_drive_temp_c() -> Option<f32> {
    use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{
        IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_PROPERTY_QUERY,
        STORAGE_TEMPERATURE_DATA_DESCRIPTOR, StorageDeviceTemperatureProperty,
    };
    use windows::core::PCWSTR;

    let path: Vec<u16> = "\\\\.\\PhysicalDrive0\0".encode_utf16().collect();
    unsafe {
        let Ok(handle) = CreateFileW(
            PCWSTR(path.as_ptr()),
            0, // metadata query requires no elevation on Windows 10/11
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        ) else {
            return None;
        };
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }

        let query = STORAGE_PROPERTY_QUERY {
            PropertyId: StorageDeviceTemperatureProperty,
            QueryType: PropertyStandardQuery,
            AdditionalParameters: [0],
        };
        #[repr(C, align(8))]
        struct AlignedBuf([u8; 512]);

        let mut out_buf = AlignedBuf([0u8; 512]);
        let mut returned = 0u32;
        let ok = DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&query as *const STORAGE_PROPERTY_QUERY).cast()),
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(out_buf.0.as_mut_ptr().cast()),
            out_buf.0.len() as u32,
            Some(&mut returned),
            None,
        )
        .is_ok();
        let _ = CloseHandle(handle);

        if !ok || (returned as usize) < std::mem::size_of::<STORAGE_TEMPERATURE_DATA_DESCRIPTOR>() {
            return None;
        }
        let desc = &*(out_buf
            .0
            .as_ptr()
            .cast::<STORAGE_TEMPERATURE_DATA_DESCRIPTOR>());
        if desc.InfoCount == 0 {
            return None;
        }
        let temp = desc.TemperatureInfo[0].Temperature;
        if (1..120).contains(&temp) {
            Some(f32::from(temp))
        } else {
            None
        }
    }
}

#[cfg(not(windows))]
pub fn read_primary_drive_temp_c() -> Option<f32> {
    None
}

/// Reads the CPU brand string once from the Windows Registry (avoids `sysinfo` PDH initialization).
#[cfg(windows)]
pub fn read_cpu_brand() -> Option<String> {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW,
        RegQueryValueExW,
    };
    use windows::core::PCWSTR;

    let subkey: Vec<u16> = "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0\0"
        .encode_utf16()
        .collect();
    let val_name: Vec<u16> = "ProcessorNameString\0".encode_utf16().collect();

    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }
        let mut kind = REG_VALUE_TYPE::default();
        let mut buf = [0u16; 256];
        let mut byte_len = (buf.len() * 2) as u32;
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(val_name.as_ptr()),
            None,
            Some(&mut kind),
            Some(buf.as_mut_ptr().cast()),
            Some(&mut byte_len),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);

        if ok && kind == REG_SZ && byte_len >= 2 {
            let wide_len = (byte_len as usize / 2).min(buf.len());
            let end = buf[..wide_len]
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(wide_len);
            let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

#[cfg(not(windows))]
pub fn read_cpu_brand() -> Option<String> {
    None
}

/// Reads average CPU clock frequency (MHz) via `CallNtPowerInformation(ProcessorInformation)` without PDH.
#[cfg(windows)]
pub fn read_cpu_avg_frequency_mhz() -> Option<f32> {
    use windows::Win32::System::Power::{
        CallNtPowerInformation, PROCESSOR_POWER_INFORMATION, ProcessorInformation,
    };
    use windows::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};

    let mut sys_info = SYSTEM_INFO::default();
    unsafe { GetSystemInfo(&mut sys_info) };
    let logical_cpus = (sys_info.dwNumberOfProcessors as usize).clamp(1, 256);
    let mut infos = vec![PROCESSOR_POWER_INFORMATION::default(); logical_cpus];
    let out_bytes = (infos.len() * std::mem::size_of::<PROCESSOR_POWER_INFORMATION>()) as u32;
    let status = unsafe {
        CallNtPowerInformation(
            ProcessorInformation,
            None,
            0,
            Some(infos.as_mut_ptr().cast()),
            out_bytes,
        )
    };
    if status.0 != 0 {
        return None;
    }
    let mut sum = 0.0f32;
    let mut count = 0u32;
    for info in &infos {
        let mhz = if info.CurrentMhz > 100 {
            info.CurrentMhz
        } else {
            info.MaxMhz
        };
        if mhz > 100 {
            sum += mhz as f32;
            count += 1;
        }
    }
    if count > 0 {
        Some(sum / count as f32)
    } else {
        None
    }
}

#[cfg(not(windows))]
pub fn read_cpu_avg_frequency_mhz() -> Option<f32> {
    None
}
