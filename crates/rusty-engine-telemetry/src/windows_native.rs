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
