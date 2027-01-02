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

/// Whether this is a portable PC with a battery. Windows and the BIOS are both asked, because
/// either may be wrong, and a desktop PC with a UPS reports a battery too.
#[cfg(windows)]
pub fn is_laptop() -> bool {
    use std::sync::OnceLock;
    use windows::Win32::System::Power::{
        GetSystemPowerStatus, POWER_PLATFORM_ROLE_V2, PlatformRoleMobile, PlatformRoleSlate,
        PowerDeterminePlatformRoleEx, SYSTEM_POWER_STATUS,
    };

    static IS_PORTABLE: OnceLock<bool> = OnceLock::new();
    let is_portable = *IS_PORTABLE.get_or_init(|| {
        let role = unsafe { PowerDeterminePlatformRoleEx(POWER_PLATFORM_ROLE_V2) };
        role == PlatformRoleMobile
            || role == PlatformRoleSlate
            || chassis_type(&read_smbios()).is_some_and(is_portable_chassis)
    });
    if !is_portable {
        return false;
    }
    const NO_BATTERY: u8 = 128;
    const UNKNOWN: u8 = 255;
    let mut status = SYSTEM_POWER_STATUS::default();
    let known = unsafe { GetSystemPowerStatus(&mut status) }.is_ok();
    !known || status.BatteryFlag == UNKNOWN || status.BatteryFlag & NO_BATTERY == 0
}

#[cfg(not(windows))]
pub fn is_laptop() -> bool {
    false
}

/// The SMBIOS structures without the header that Windows puts before them.
#[cfg(windows)]
fn read_smbios() -> Vec<u8> {
    use windows::Win32::System::SystemInformation::{
        FIRMWARE_TABLE_PROVIDER, GetSystemFirmwareTable,
    };
    const HEADER: usize = 8;
    let provider = FIRMWARE_TABLE_PROVIDER(u32::from_be_bytes(*b"RSMB"));
    let size = unsafe { GetSystemFirmwareTable(provider, 0, None) } as usize;
    let mut data = vec![0u8; size];
    let written = unsafe { GetSystemFirmwareTable(provider, 0, Some(&mut data)) } as usize;
    if written <= HEADER || written > size {
        return Vec::new();
    }
    data[HEADER..written].to_vec()
}

/// Type of the case from the SMBIOS structure 3 (System Enclosure).
fn chassis_type(mut table: &[u8]) -> Option<u8> {
    while let [kind, length, ..] = *table {
        let length = usize::from(length);
        if length < 4 || length > table.len() {
            return None;
        }
        if kind == 3 {
            // The highest bit says whether the case has a lock.
            return table[..length].get(5).map(|t| t & 0x7F);
        }
        // Strings follow the structure, up to two zero bytes.
        let strings = &table[length..];
        let end = strings.windows(2).position(|w| w == [0, 0])?;
        table = &strings[end + 2..];
    }
    None
}

/// Portable, laptop, notebook, hand held, sub notebook, tablet, convertible and detachable.
fn is_portable_chassis(kind: u8) -> bool {
    matches!(kind, 8..=11 | 14 | 30..=32)
}

/// Sends a query without input to a disk or volume such as `\\.\C:`. Needs no elevation.
#[cfg(windows)]
fn query_device<T: Default>(path: &str, control_code: u32) -> Option<T> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::core::PCWSTR;

    let path: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let mut output = T::default();
    let mut returned = 0u32;
    // SAFETY: `path` is NUL-terminated, the output buffer has the size that is passed, the callers
    // use plain C structs for `T`, and the handle is closed right after the query.
    unsafe {
        let handle = CreateFileW(
            PCWSTR(path.as_ptr()),
            0, // metadata query, no elevation needed
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .ok()?;
        let ok = DeviceIoControl(
            handle,
            control_code,
            None,
            0,
            Some((&raw mut output).cast()),
            std::mem::size_of::<T>() as u32,
            Some(&mut returned),
            None,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        ok.then_some(output)
    }
}

/// Finds the physical disk behind a drive letter such as `C:`.
#[cfg(windows)]
pub fn physical_drive_number(drive: &str) -> Option<u32> {
    use windows::Win32::System::Ioctl::{IOCTL_STORAGE_GET_DEVICE_NUMBER, STORAGE_DEVICE_NUMBER};

    let path = format!(r"\\.\{drive}");
    query_device::<STORAGE_DEVICE_NUMBER>(&path, IOCTL_STORAGE_GET_DEVICE_NUMBER)
        .map(|n| n.DeviceNumber)
}

#[cfg(not(windows))]
pub fn physical_drive_number(_drive: &str) -> Option<u32> {
    None
}

/// Idle time of a physical disk and the time of the query, in the same unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskIdleSample {
    pub disk_number: u32,
    pub idle: i64,
    pub at: i64,
}

impl DiskIdleSample {
    /// Share of time the disk was busy since `earlier`: the "Active time" of Task Manager.
    pub fn busy_percent_since(&self, earlier: &Self) -> Option<f32> {
        let elapsed = self.at - earlier.at;
        if self.disk_number != earlier.disk_number || elapsed <= 0 {
            return None;
        }
        let idle = (self.idle - earlier.idle) as f64 / elapsed as f64;
        Some(((1.0 - idle) * 100.0).clamp(0.0, 100.0) as f32)
    }
}

/// Asks the disk itself: the `PhysicalDisk` performance counters are missing on some PCs.
#[cfg(windows)]
pub fn read_disk_idle(disk_number: u32) -> Option<DiskIdleSample> {
    use windows::Win32::System::Ioctl::{DISK_PERFORMANCE, IOCTL_DISK_PERFORMANCE};

    let path = format!(r"\\.\PhysicalDrive{disk_number}");
    query_device::<DISK_PERFORMANCE>(&path, IOCTL_DISK_PERFORMANCE).map(|p| DiskIdleSample {
        disk_number,
        idle: p.IdleTime,
        at: p.QueryTime,
    })
}

#[cfg(not(windows))]
pub fn read_disk_idle(_disk_number: u32) -> Option<DiskIdleSample> {
    None
}

/// Reads the temperature (°C) of a physical NVMe / SATA disk via Windows `StorageDeviceTemperatureProperty`.
#[cfg(windows)]
pub fn read_drive_temp_c(disk_number: u32) -> Option<f32> {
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

    let path: Vec<u16> = format!("\\\\.\\PhysicalDrive{disk_number}\0")
        .encode_utf16()
        .collect();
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
pub fn read_drive_temp_c(_disk_number: u32) -> Option<f32> {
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

/// Reads the average base clock (MHz) via `CallNtPowerInformation(ProcessorInformation)`.
/// `CurrentMhz` is no live clock: current Windows versions report the base clock there too.
#[cfg(windows)]
pub fn read_cpu_base_frequency_mhz() -> Option<f32> {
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
        let mhz = info.MaxMhz;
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
pub fn read_cpu_base_frequency_mhz() -> Option<f32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_of_the_case_is_found_after_other_structures() {
        let table = |chassis: u8| {
            let mut t = vec![0, 6, 0, 0, 1, 2];
            t.extend(b"BIOS\0v1\0\0");
            t.extend([1, 5, 1, 0, 9, 0, 0]); // no strings
            t.extend([3, 7, 2, 0, 1, chassis, 0]);
            t.extend(b"Maker\0\0");
            t
        };
        assert_eq!(chassis_type(&table(3)), Some(3));
        assert_eq!(chassis_type(&table(10 | 0x80)), Some(10));
        assert!(is_portable_chassis(10) && is_portable_chassis(31));
        assert!(!is_portable_chassis(3) && !is_portable_chassis(13));
        assert_eq!(chassis_type(&[]), None);
        assert_eq!(chassis_type(&table(3)[..20]), None);
        assert_eq!(chassis_type(&[3, 200, 0, 0]), None);
    }

    #[cfg(windows)]
    #[test]
    fn this_pc_reports_its_case() {
        let chassis = chassis_type(&read_smbios());
        println!("chassis {chassis:?}, laptop {}", is_laptop());
    }

    #[test]
    fn disk_activity_is_the_time_without_idle() {
        let sample = |disk_number, idle, at| DiskIdleSample {
            disk_number,
            idle,
            at,
        };
        let first = sample(0, 1_000, 10_000);
        assert_eq!(
            sample(0, 8_500, 20_000).busy_percent_since(&first),
            Some(25.0)
        );
        // The idle counter may run slightly ahead of the clock.
        assert_eq!(
            sample(0, 11_010, 20_000).busy_percent_since(&first),
            Some(0.0)
        );
        assert_eq!(first.busy_percent_since(&first), None);
        assert_eq!(sample(1, 8_500, 20_000).busy_percent_since(&first), None);
    }
}
