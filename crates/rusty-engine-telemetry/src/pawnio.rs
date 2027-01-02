//! Native Rust interface for the signed Windows **PawnIO** driver (`https://pawnio.eu/`).
//! Supports AMD Family 17h–1Ah (including Ryzen 5 9600X Zen 5 / Granite Ridge `0x1A44`)
//! via SMN thermal register `0x00059800` (`THM_TCON_CUR_TMP`) and AMD RAPL MSRs (`0xC0010299`/`0xC001029B`).
//! Intel Core CPUs are read through the signed `IntelMSR` module: package temperature from the digital
//! thermal sensor and package power from RAPL. HWiNFO64 Shared Memory (`hwinfo_shm.rs`) is the fallback.

#[derive(Debug, Clone, Default)]
pub struct PawnIoCpuReading {
    pub temp_c: Option<f32>,
    pub package_power_watts: Option<f32>,
    pub clock_mhz: Option<f32>,
}

/// Decodes AMD Family 17h–1Ah `THM_TCON_CUR_TMP` (SMN register `0x00059800`) into °C.
/// Per AMD PPR (Family 17h, 19h, 1Ah / Zen 5 Granite Ridge):
/// - Bits [31:21]: temperature in 0.125°C steps
/// - Bit 19 (`CUR_TEMP_RANGE_SEL`): when set, subtract 49.0°C offset
pub fn decode_amd_smn_tctl_temp(raw_smn: u32) -> Option<f32> {
    let raw_steps = (raw_smn >> 21) & 0x7FF;
    let mut temp = (raw_steps as f32) * 0.125;
    if (raw_smn & (1 << 19)) != 0 {
        temp -= 49.0;
    }
    if (0.5..140.0).contains(&temp) {
        Some(temp)
    } else {
        None
    }
}

/// Decodes the RAPL energy status unit (joules per tick) of AMD `MSR_PWR_UNIT` (0xC0010299) and
/// Intel `MSR_RAPL_POWER_UNIT` (0x606). Bits [12:8] encode ESU => unit = 0.5^ESU joules.
pub fn decode_rapl_energy_unit(msr_pwr_unit: u64) -> f64 {
    let esu = ((msr_pwr_unit >> 8) & 0x1F) as u32;
    0.5f64.powi(esu as i32)
}

/// Decodes the Intel package temperature (°C). `IA32_PACKAGE_THERM_STATUS` (0x1B1) counts the degrees
/// left (bits [22:16]) until the limit in `MSR_TEMPERATURE_TARGET` (0x1A2, bits [23:16]).
pub fn decode_intel_package_temp(therm_status: u64, temperature_target: u64) -> Option<f32> {
    let limit = (temperature_target >> 16) & 0xFF;
    let below_limit = (therm_status >> 16) & 0x7F;
    if !(60..=130).contains(&limit) {
        return None;
    }
    let temp = limit as f32 - below_limit as f32;
    (temp > 0.0).then_some(temp)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuVendor {
    Amd,
    Intel,
}

impl CpuVendor {
    pub fn detect() -> Option<Self> {
        #[cfg(target_arch = "x86_64")]
        {
            let id = std::arch::x86_64::__cpuid(0);
            let mut name = [0u8; 12];
            name[..4].copy_from_slice(&id.ebx.to_le_bytes());
            name[4..8].copy_from_slice(&id.edx.to_le_bytes());
            name[8..].copy_from_slice(&id.ecx.to_le_bytes());
            Self::from_id(&name)
        }
        #[cfg(not(target_arch = "x86_64"))]
        None
    }

    fn from_id(id: &[u8]) -> Option<Self> {
        match id {
            b"AuthenticAMD" => Some(Self::Amd),
            b"GenuineIntel" => Some(Self::Intel),
            _ => None,
        }
    }

    /// Signed PawnIO module that reads this vendor's CPUs.
    #[cfg(windows)]
    fn module_file(self) -> &'static str {
        match self {
            Self::Amd => "AMDFamily17.bin",
            Self::Intel => "IntelMSR.bin",
        }
    }
}

/// Checks if the signed PawnIO driver is installed on Windows.
#[cfg(windows)]
pub fn is_pawnio_installed() -> bool {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegOpenKeyExW,
    };
    use windows::core::PCWSTR;

    let subkey: Vec<u16> = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\PawnIO\0"
        .encode_utf16()
        .collect();
    let mut hkey = HKEY::default();
    let res = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
    };
    if res.is_ok() {
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        true
    } else {
        false
    }
}

#[cfg(not(windows))]
pub fn is_pawnio_installed() -> bool {
    false
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use libloading::Library;
    use std::ffi::{c_char, c_int, c_void};
    use std::path::PathBuf;
    use std::time::Instant;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };
    use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
    use windows::core::PCWSTR;

    type PawnIoHandle = *mut c_void;
    type FnOpen = unsafe extern "C" fn(*mut PawnIoHandle) -> c_int;
    type FnClose = unsafe extern "C" fn(PawnIoHandle) -> c_int;
    type FnLoad = unsafe extern "C" fn(PawnIoHandle, *const u8, usize) -> c_int;
    type FnExecute = unsafe extern "C" fn(
        PawnIoHandle,
        *const c_char,
        *const u64,
        usize,
        *mut u64,
        usize,
        *mut usize,
    ) -> c_int;

    const AMD_SMN_THM_TCON_CUR_TMP: u64 = 0x0005_9800;
    const MSR_AMD_PWR_UNIT: u64 = 0xC001_0299;
    const MSR_AMD_PKG_ENERGY_STAT: u64 = 0xC001_029B;
    const MSR_INTEL_TEMPERATURE_TARGET: u64 = 0x1A2;
    const MSR_INTEL_PACKAGE_THERM_STATUS: u64 = 0x1B1;
    const MSR_INTEL_RAPL_POWER_UNIT: u64 = 0x606;
    const MSR_INTEL_PKG_ENERGY_STATUS: u64 = 0x611;

    pub struct PawnIoClient {
        vendor: CpuVendor,
        lib: Library,
        handle: PawnIoHandle,
        pci_mutex: Option<HANDLE>,
        energy_unit_j: Option<f64>,
        last_energy_raw: Option<(u32, Instant)>,
    }

    unsafe impl Send for PawnIoClient {}

    impl PawnIoClient {
        /// Attempts to open `PawnIOLib.dll` from trusted absolute install locations and load
        /// the signed module for the installed CPU: `AMDFamily17.bin` for Ryzen Family 17h–1Ah
        /// (including 9600X) or `IntelMSR.bin` for Intel Core.
        pub fn try_open() -> Option<Self> {
            let vendor = CpuVendor::detect()?;
            // Avoid relative DLL search-order hijacking in elevated processes: use absolute paths only.
            let mut dll_candidates = Vec::new();
            if let Some(install_dir) = read_pawnio_install_location() {
                dll_candidates.push(install_dir.join("PawnIOLib.dll"));
            }
            dll_candidates.push(PathBuf::from(r"C:\Program Files\PawnIO\PawnIOLib.dll"));

            let lib = dll_candidates
                .into_iter()
                .filter(|p| p.is_file())
                .find_map(|p| unsafe { Library::new(p).ok() })?;

            // Locate the signed module before opening the kernel handle so early exit cannot leak it.
            let mod_bytes = find_module_bytes(vendor.module_file())?;

            let mut handle: PawnIoHandle = std::ptr::null_mut();
            let opened = unsafe {
                lib.get::<FnOpen>(b"pawnio_open\0")
                    .ok()
                    .is_some_and(|f| f(&mut handle) >= 0 && !handle.is_null())
            };
            if !opened {
                return None;
            }

            // Construct client immediately so Drop always calls pawnio_close(handle) on any error path.
            let mut client = Self {
                vendor,
                lib,
                handle,
                pci_mutex: None,
                energy_unit_j: None,
                last_energy_raw: None,
            };

            let loaded = unsafe {
                client
                    .lib
                    .get::<FnLoad>(b"pawnio_load\0")
                    .ok()
                    .is_some_and(|f| f(client.handle, mod_bytes.as_ptr(), mod_bytes.len()) >= 0)
            };
            if !loaded {
                return None;
            }

            // Global PCI mutex shared with HWiNFO64 / LibreHardwareMonitor for safe SMN access
            if vendor == CpuVendor::Amd {
                let mutex_name: Vec<u16> = "Global\\Access_PCI\0".encode_utf16().collect();
                client.pci_mutex =
                    unsafe { CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr())).ok() };
            }

            let unit_msr = match vendor {
                CpuVendor::Amd => MSR_AMD_PWR_UNIT,
                CpuVendor::Intel => MSR_INTEL_RAPL_POWER_UNIT,
            };
            client.energy_unit_j = client.read_msr(unit_msr).map(decode_rapl_energy_unit);

            Some(client)
        }

        fn execute(&self, fn_name: &[u8], input: &[u64]) -> Option<u64> {
            let mut out = [0u64; 1];
            let mut out_len = 0usize;
            let rc = unsafe {
                let exec = self.lib.get::<FnExecute>(b"pawnio_execute\0").ok()?;
                exec(
                    self.handle,
                    fn_name.as_ptr().cast(),
                    input.as_ptr(),
                    input.len(),
                    out.as_mut_ptr(),
                    out.len(),
                    &mut out_len,
                )
            };
            if rc >= 0 && out_len >= 1 {
                Some(out[0])
            } else {
                None
            }
        }

        fn read_msr(&self, msr: u64) -> Option<u64> {
            self.execute(b"ioctl_read_msr\0", &[msr])
        }

        fn read_smn(&self, offset: u64) -> Option<u32> {
            // Never perform concurrent PCI 0xCF8/0xCFC SMN transactions without holding Global\Access_PCI.
            let mutex = self.pci_mutex?;
            let w = unsafe { WaitForSingleObject(mutex, 50) };
            if w != WAIT_OBJECT_0 && w != WAIT_ABANDONED {
                return None;
            }

            let val = self
                .execute(b"ioctl_read_smn\0", &[offset])
                .map(|v| v as u32);

            unsafe {
                let _ = ReleaseMutex(mutex);
            }
            val
        }

        pub fn read_cpu(&mut self) -> PawnIoCpuReading {
            let (temp_c, energy_msr) = match self.vendor {
                CpuVendor::Amd => (
                    self.read_smn(AMD_SMN_THM_TCON_CUR_TMP)
                        .and_then(decode_amd_smn_tctl_temp),
                    MSR_AMD_PKG_ENERGY_STAT,
                ),
                CpuVendor::Intel => (
                    self.read_msr(MSR_INTEL_PACKAGE_THERM_STATUS)
                        .zip(self.read_msr(MSR_INTEL_TEMPERATURE_TARGET))
                        .and_then(|(status, target)| decode_intel_package_temp(status, target)),
                    MSR_INTEL_PKG_ENERGY_STATUS,
                ),
            };

            let package_power_watts = if let (Some(unit), Some(energy_msr)) =
                (self.energy_unit_j, self.read_msr(energy_msr))
            {
                let cur = (energy_msr & 0xFFFF_FFFF) as u32;
                let now = Instant::now();
                let watts = self.last_energy_raw.and_then(|(prev, prev_t)| {
                    let dt = now.duration_since(prev_t).as_secs_f64();
                    if dt < 0.1 {
                        return None;
                    }
                    let delta = cur.wrapping_sub(prev) as f64;
                    let w = (delta * unit) / dt;
                    (0.0..500.0).contains(&w).then_some(w as f32)
                });
                self.last_energy_raw = Some((cur, now));
                watts
            } else {
                None
            };

            PawnIoCpuReading {
                temp_c,
                package_power_watts,
                clock_mhz: None,
            }
        }
    }

    impl Drop for PawnIoClient {
        fn drop(&mut self) {
            unsafe {
                if !self.handle.is_null()
                    && let Ok(close) = self.lib.get::<FnClose>(b"pawnio_close\0")
                {
                    let _ = close(self.handle);
                }
                if let Some(m) = self.pci_mutex {
                    let _ = CloseHandle(m);
                }
            }
        }
    }

    fn read_pawnio_install_location() -> Option<PathBuf> {
        let subkey: Vec<u16> = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\PawnIO\0"
            .encode_utf16()
            .collect();
        let val_name: Vec<u16> = "InstallLocation\0".encode_utf16().collect();
        let mut hkey = HKEY::default();
        unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(subkey.as_ptr()),
                0,
                KEY_READ,
                &mut hkey,
            )
            .ok()
            .ok()?;
            let mut kind = windows::Win32::System::Registry::REG_VALUE_TYPE::default();
            let mut buf = [0u16; 260];
            let mut byte_len = (buf.len() * 2) as u32;
            let res = RegQueryValueExW(
                hkey,
                PCWSTR(val_name.as_ptr()),
                None,
                Some(&mut kind),
                Some(buf.as_mut_ptr().cast()),
                Some(&mut byte_len),
            );
            let _ = RegCloseKey(hkey);
            if res.is_ok() && kind == REG_SZ && byte_len >= 2 {
                let wide_len = (byte_len as usize / 2).min(buf.len());
                let end = buf[..wide_len]
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(wide_len);
                let s = String::from_utf16_lossy(&buf[..end]);
                if !s.trim().is_empty() {
                    return Some(PathBuf::from(s.trim()));
                }
            }
        }
        None
    }

    fn find_module_bytes(file_name: &str) -> Option<Vec<u8>> {
        let mut paths = Vec::new();
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            paths.push(dir.join("pawnio").join(file_name));
            paths.push(dir.join(file_name));
        }
        if let Some(install_dir) = read_pawnio_install_location() {
            paths.push(install_dir.join("modules").join(file_name));
            paths.push(install_dir.join(file_name));
        }
        paths.push(PathBuf::from(r"C:\Program Files\PawnIO\modules").join(file_name));
        paths.into_iter().find_map(|p| std::fs::read(p).ok())
    }
}

#[cfg(windows)]
pub use win_impl::PawnIoClient;

#[cfg(not(windows))]
pub struct PawnIoClient;

#[cfg(not(windows))]
impl PawnIoClient {
    pub fn try_open() -> Option<Self> {
        None
    }
    pub fn read_cpu(&mut self) -> PawnIoCpuReading {
        PawnIoCpuReading::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intel_package_temperature_is_the_distance_to_the_limit() {
        // Limit 100 °C, 58 degrees below it; the neighbouring status bits must not matter.
        let target = 0x0064_1400;
        assert_eq!(decode_intel_package_temp(0x883A_0842, target), Some(42.0));
        assert_eq!(decode_intel_package_temp(0, target), Some(100.0));
        assert_eq!(decode_intel_package_temp(0x883A_0842, 0), None);
    }

    #[test]
    fn intel_rapl_unit_is_61_microjoules() {
        // Usual value on Intel Core: ESU = 14.
        assert!((decode_rapl_energy_unit(0x000A_0E03) - 6.103515625e-5).abs() < 1e-12);
    }

    #[test]
    fn cpu_vendor_comes_from_the_cpuid_name() {
        assert_eq!(CpuVendor::from_id(b"GenuineIntel"), Some(CpuVendor::Intel));
        assert_eq!(CpuVendor::from_id(b"AuthenticAMD"), Some(CpuVendor::Amd));
        assert_eq!(CpuVendor::from_id(b"Microsoft Hv"), None);
    }
}
