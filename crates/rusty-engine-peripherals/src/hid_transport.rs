use std::time::Duration;

/// Metadata for an enumerated USB/Bluetooth HID collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HidDeviceInfo {
    pub path: String,
    pub vendor_id: u16,
    pub product_id: u16,
    pub usage_page: u16,
    pub usage: u16,
    pub interface_number: Option<i32>,
    pub product_string: Option<String>,
    pub manufacturer_string: Option<String>,
    pub input_report_len: usize,
    pub output_report_len: usize,
    pub feature_report_len: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum HidError {
    #[error("failed to open HID device: {0}")]
    OpenFailed(String),
    #[error("HID I/O error: {0}")]
    Io(String),
    #[error("HID timeout")]
    Timeout,
    #[error("HID unsupported on this platform")]
    Unsupported,
}

/// Abstract open HID handle (mockable in tests, Win32-backed on Windows).
pub trait HidHandle: Send {
    fn write_output(&mut self, data: &[u8]) -> Result<usize, HidError>;
    fn read_input(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize, HidError>;
    fn send_feature_report(&mut self, data: &[u8]) -> Result<(), HidError>;
    fn get_feature_report(&mut self, report_id: u8, buf: &mut [u8]) -> Result<usize, HidError>;
}

/// Enumerates and opens HID devices.
pub trait HidTransport: Send + Sync {
    fn enumerate(&self) -> Vec<HidDeviceInfo>;
    fn open(&self, path: &str, read_write: bool) -> Result<Box<dyn HidHandle>, HidError>;
}

#[cfg(not(windows))]
pub struct PlatformHidTransport;

#[cfg(not(windows))]
impl PlatformHidTransport {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(not(windows))]
impl Default for PlatformHidTransport {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(windows))]
impl HidTransport for PlatformHidTransport {
    fn enumerate(&self) -> Vec<HidDeviceInfo> {
        Vec::new()
    }

    fn open(&self, _path: &str, _read_write: bool) -> Result<Box<dyn HidHandle>, HidError> {
        Err(HidError::Unsupported)
    }
}

#[cfg(windows)]
mod win32_hid {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
        SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList,
        SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    };
    use windows::Win32::Devices::HumanInterfaceDevice::{
        HIDD_ATTRIBUTES, HIDP_CAPS, HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetFeature,
        HidD_GetHidGuid, HidD_GetManufacturerString, HidD_GetPreparsedData, HidD_GetProductString,
        HidD_SetFeature, HidP_GetCaps, PHIDP_PREPARSED_DATA,
    };
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile, WriteFile,
    };
    use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::core::PCWSTR;

    pub struct PlatformHidTransport;

    impl PlatformHidTransport {
        pub fn new() -> Self {
            Self
        }
    }

    impl Default for PlatformHidTransport {
        fn default() -> Self {
            Self::new()
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        OsString::from(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn parse_interface_number(path: &str) -> Option<i32> {
        let lower = path.to_ascii_lowercase();
        let idx = lower.find("&mi_")?;
        let hex = lower.get(idx + 4..idx + 6)?;
        i32::from_str_radix(hex, 16).ok()
    }

    fn read_hid_string(
        handle: HANDLE,
        getter: unsafe fn(HANDLE, *mut core::ffi::c_void, u32) -> bool,
    ) -> Option<String> {
        let mut buf = [0u16; 128];
        let ok = unsafe {
            getter(
                handle,
                buf.as_mut_ptr().cast(),
                (buf.len() * std::mem::size_of::<u16>()) as u32,
            )
        };
        if !ok {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = OsString::from_wide(&buf[..len])
            .to_string_lossy()
            .trim()
            .to_string();
        if s.is_empty() { None } else { Some(s) }
    }

    impl HidTransport for PlatformHidTransport {
        fn enumerate(&self) -> Vec<HidDeviceInfo> {
            let mut result = Vec::new();
            unsafe {
                let hid_guid = HidD_GetHidGuid();
                let Ok(dev_info) = SetupDiGetClassDevsW(
                    Some(&hid_guid),
                    PCWSTR::null(),
                    None,
                    DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
                ) else {
                    return result;
                };

                let mut index = 0u32;
                loop {
                    let mut iface_data = SP_DEVICE_INTERFACE_DATA {
                        cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                        ..Default::default()
                    };

                    if SetupDiEnumDeviceInterfaces(
                        dev_info,
                        None,
                        &hid_guid,
                        index,
                        &mut iface_data,
                    )
                    .is_err()
                    {
                        break;
                    }
                    index += 1;

                    let mut required = 0u32;
                    let _ = SetupDiGetDeviceInterfaceDetailW(
                        dev_info,
                        &iface_data,
                        None,
                        0,
                        Some(&mut required),
                        None,
                    );
                    let min_detail_size = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
                    if (required as usize) < min_detail_size {
                        continue;
                    }

                    let mut detail_buf = vec![0u32; (required as usize).div_ceil(4)];
                    let detail_ptr = detail_buf
                        .as_mut_ptr()
                        .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
                    (*detail_ptr).cbSize = min_detail_size as u32;

                    if SetupDiGetDeviceInterfaceDetailW(
                        dev_info,
                        &iface_data,
                        Some(detail_ptr),
                        required,
                        None,
                        None,
                    )
                    .is_err()
                    {
                        continue;
                    }

                    let path_offset =
                        std::mem::offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath);
                    let max_u16s = (required as usize).saturating_sub(path_offset) / 2;
                    let path_ptr = std::ptr::addr_of!((*detail_ptr).DevicePath) as *const u16;
                    let mut len = 0usize;
                    while len < max_u16s && *path_ptr.add(len) != 0 {
                        len += 1;
                    }
                    let path = OsString::from_wide(std::slice::from_raw_parts(path_ptr, len))
                        .to_string_lossy()
                        .to_string();

                    let wide_path = to_wide(&path);
                    // Open with access = 0 (metadata query only) so even exclusive devices can be enumerated safely.
                    let Ok(handle) = CreateFileW(
                        PCWSTR(wide_path.as_ptr()),
                        0,
                        FILE_SHARE_READ | FILE_SHARE_WRITE,
                        None,
                        OPEN_EXISTING,
                        FILE_ATTRIBUTE_NORMAL,
                        None,
                    ) else {
                        continue;
                    };
                    if handle == INVALID_HANDLE_VALUE {
                        continue;
                    }

                    let mut attrs = HIDD_ATTRIBUTES {
                        Size: std::mem::size_of::<HIDD_ATTRIBUTES>() as u32,
                        ..Default::default()
                    };
                    let mut preparsed = PHIDP_PREPARSED_DATA::default();
                    let mut caps = HIDP_CAPS::default();

                    let ok_attrs = HidD_GetAttributes(handle, &mut attrs).as_bool();
                    let ok_caps = if HidD_GetPreparsedData(handle, &mut preparsed).as_bool() {
                        let res = HidP_GetCaps(preparsed, &mut caps).is_ok();
                        let _ = HidD_FreePreparsedData(preparsed);
                        res
                    } else {
                        false
                    };

                    if ok_attrs && ok_caps {
                        let product_string = read_hid_string(handle, |h, b, l| {
                            HidD_GetProductString(h, b, l).as_bool()
                        });
                        let manufacturer_string = read_hid_string(handle, |h, b, l| {
                            HidD_GetManufacturerString(h, b, l).as_bool()
                        });
                        result.push(HidDeviceInfo {
                            interface_number: parse_interface_number(&path),
                            path,
                            vendor_id: attrs.VendorID,
                            product_id: attrs.ProductID,
                            usage_page: caps.UsagePage,
                            usage: caps.Usage,
                            product_string,
                            manufacturer_string,
                            input_report_len: usize::from(caps.InputReportByteLength),
                            output_report_len: usize::from(caps.OutputReportByteLength),
                            feature_report_len: usize::from(caps.FeatureReportByteLength),
                        });
                    }

                    let _ = CloseHandle(handle);
                }

                let _ = SetupDiDestroyDeviceInfoList(dev_info);
            }
            result
        }

        fn open(&self, path: &str, read_write: bool) -> Result<Box<dyn HidHandle>, HidError> {
            let wide = to_wide(path);
            let access = if read_write {
                GENERIC_READ.0 | GENERIC_WRITE.0
            } else {
                0
            };
            let handle = unsafe {
                CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    access,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    None,
                )
            }
            .map_err(|e| HidError::OpenFailed(e.to_string()))?;

            if handle == INVALID_HANDLE_VALUE {
                return Err(HidError::OpenFailed("INVALID_HANDLE_VALUE".to_string()));
            }

            Ok(Box::new(Win32HidHandle { handle }))
        }
    }

    struct Win32HidHandle {
        handle: HANDLE,
    }

    unsafe impl Send for Win32HidHandle {}

    impl Drop for Win32HidHandle {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }

    impl HidHandle for Win32HidHandle {
        fn write_output(&mut self, data: &[u8]) -> Result<usize, HidError> {
            unsafe {
                let event = CreateEventW(None, true, false, PCWSTR::null())
                    .map_err(|e| HidError::Io(e.to_string()))?;
                let mut overlapped = OVERLAPPED {
                    hEvent: event,
                    ..Default::default()
                };
                let mut written = 0u32;
                let res = WriteFile(self.handle, Some(data), None, Some(&mut overlapped));
                let out = match res {
                    Ok(()) => GetOverlappedResult(self.handle, &overlapped, &mut written, false)
                        .map(|()| written as usize)
                        .map_err(|e| HidError::Io(e.to_string())),
                    Err(_) if GetLastError() == ERROR_IO_PENDING => {
                        match WaitForSingleObject(event, 500) {
                            WAIT_OBJECT_0 => {
                                GetOverlappedResult(self.handle, &overlapped, &mut written, false)
                                    .map(|()| written as usize)
                                    .map_err(|e| HidError::Io(e.to_string()))
                            }
                            WAIT_TIMEOUT => {
                                let _ = CancelIoEx(self.handle, Some(&overlapped));
                                let mut ignored = 0u32;
                                let _ = GetOverlappedResult(
                                    self.handle,
                                    &overlapped,
                                    &mut ignored,
                                    true,
                                );
                                Err(HidError::Timeout)
                            }
                            _ => {
                                let _ = CancelIoEx(self.handle, Some(&overlapped));
                                let mut ignored = 0u32;
                                let _ = GetOverlappedResult(
                                    self.handle,
                                    &overlapped,
                                    &mut ignored,
                                    true,
                                );
                                Err(HidError::Io("wait failed".to_string()))
                            }
                        }
                    }
                    Err(e) => Err(HidError::Io(e.to_string())),
                };
                let _ = CloseHandle(event);
                out
            }
        }

        fn read_input(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize, HidError> {
            unsafe {
                let event = CreateEventW(None, true, false, PCWSTR::null())
                    .map_err(|e| HidError::Io(e.to_string()))?;
                let mut overlapped = OVERLAPPED {
                    hEvent: event,
                    ..Default::default()
                };
                let mut read = 0u32;
                let res = ReadFile(self.handle, Some(buf), None, Some(&mut overlapped));
                let out = match res {
                    Ok(()) => GetOverlappedResult(self.handle, &overlapped, &mut read, false)
                        .map(|()| read as usize)
                        .map_err(|e| HidError::Io(e.to_string())),
                    Err(_) if GetLastError() == ERROR_IO_PENDING => {
                        let ms = timeout.as_millis().min(u32::MAX as u128) as u32;
                        match WaitForSingleObject(event, ms) {
                            WAIT_OBJECT_0 => {
                                GetOverlappedResult(self.handle, &overlapped, &mut read, false)
                                    .map(|()| read as usize)
                                    .map_err(|e| HidError::Io(e.to_string()))
                            }
                            WAIT_TIMEOUT => {
                                let _ = CancelIoEx(self.handle, Some(&overlapped));
                                let mut ignored = 0u32;
                                let _ = GetOverlappedResult(
                                    self.handle,
                                    &overlapped,
                                    &mut ignored,
                                    true,
                                );
                                Err(HidError::Timeout)
                            }
                            _ => {
                                let _ = CancelIoEx(self.handle, Some(&overlapped));
                                let mut ignored = 0u32;
                                let _ = GetOverlappedResult(
                                    self.handle,
                                    &overlapped,
                                    &mut ignored,
                                    true,
                                );
                                Err(HidError::Io("wait failed".to_string()))
                            }
                        }
                    }
                    Err(e) => Err(HidError::Io(e.to_string())),
                };
                let _ = CloseHandle(event);
                out
            }
        }

        fn send_feature_report(&mut self, data: &[u8]) -> Result<(), HidError> {
            let ok = unsafe {
                HidD_SetFeature(self.handle, data.as_ptr().cast(), data.len() as u32).as_bool()
            };
            if ok {
                Ok(())
            } else {
                Err(HidError::Io(format!(
                    "HidD_SetFeature failed (err={:?})",
                    unsafe { GetLastError() }
                )))
            }
        }

        fn get_feature_report(&mut self, report_id: u8, buf: &mut [u8]) -> Result<usize, HidError> {
            if buf.is_empty() {
                return Err(HidError::Io("empty buffer".to_string()));
            }
            buf[0] = report_id;
            let ok = unsafe {
                HidD_GetFeature(self.handle, buf.as_mut_ptr().cast(), buf.len() as u32).as_bool()
            };
            if ok {
                Ok(buf.len())
            } else {
                Err(HidError::Io(format!(
                    "HidD_GetFeature failed (err={:?})",
                    unsafe { GetLastError() }
                )))
            }
        }
    }
}

#[cfg(windows)]
pub use win32_hid::PlatformHidTransport;
