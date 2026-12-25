//! Windows system helpers: SingleInstanceGuard, Registry Autostart, UAC elevation,
//! PawnIO SHA-256 verified setup launcher, and working-set RAM trimming.

use std::fs::File;
use std::io::Read;
use std::path::PathBuf;

use sha2::{Digest, Sha256};

pub const PAWNIO_WEBSITE: &str = "https://pawnio.eu/";
#[allow(dead_code)]
pub const PAWNIO_VERSION: &str = "2.2.0";
pub const PAWNIO_SETUP_FILENAME: &str = "PawnIO_setup.exe";
pub const PAWNIO_SETUP_SHA256: &str =
    "1f519a22e47187f70a1379a48ca604981c4fcf694f4e65b734aaa74a9fba3032";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PawnIoSetupResult {
    NotInstalled,
    Installed,
    RestartRequired,
}

/// Returns path to `PawnIO_setup.exe` next to our executable if its SHA-256 matches the pinned official hash.
pub fn find_verified_pawnio_setup() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let candidate = exe.parent()?.join(PAWNIO_SETUP_FILENAME);
    let mut file = File::open(&candidate).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let hex: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if hex.eq_ignore_ascii_case(PAWNIO_SETUP_SHA256) {
        Some(candidate)
    } else {
        None
    }
}

pub fn is_pawnio_bundled() -> bool {
    find_verified_pawnio_setup().is_some()
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::process::Command;
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0,
    };
    use windows::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
        RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, CreateMutexW, GetCurrentProcess, OpenProcessToken, ReleaseMutex, SetEvent,
        WaitForSingleObject,
    };
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, SW_SHOWNORMAL};
    use windows::core::PCWSTR;

    const RUN_KEY_PATH: &str = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Run";
    const APP_REG_NAME: &str = "RustyEngine";
    const LEGACY_REG_NAMES: [&str; 2] = [
        "SteelSeriesEngine.ResourceMonitor",
        "SteelSeries.SysMonitor",
    ];
    const MUTEX_NAME: &str = "Local\\RustyEngine";
    const SHOW_EVENT_NAME: &str = "Local\\RustyEngine.Show";
    const EXIT_EVENT_NAME: &str = "Local\\RustyEngine.Exit";

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub struct SingleInstanceGuard {
        mutex: HANDLE,
        show_event: HANDLE,
        exit_event: HANDLE,
    }

    unsafe impl Send for SingleInstanceGuard {}
    unsafe impl Sync for SingleInstanceGuard {}

    impl SingleInstanceGuard {
        pub fn try_acquire(is_elevated: bool, show_existing: bool) -> Option<Self> {
            let m_name = to_wide(MUTEX_NAME);
            let s_name = to_wide(SHOW_EVENT_NAME);
            let e_name = to_wide(EXIT_EVENT_NAME);

            unsafe {
                let mutex = CreateMutexW(None, true, PCWSTR(m_name.as_ptr())).ok()?;
                let already_exists = GetLastError() == ERROR_ALREADY_EXISTS;
                let show_event = CreateEventW(None, false, false, PCWSTR(s_name.as_ptr())).ok()?;
                let exit_event = CreateEventW(None, false, false, PCWSTR(e_name.as_ptr())).ok()?;

                if already_exists {
                    if is_elevated {
                        let _ = SetEvent(exit_event);
                        let w = WaitForSingleObject(mutex, 12_000);
                        if w != WAIT_OBJECT_0 {
                            let _ = CloseHandle(show_event);
                            let _ = CloseHandle(exit_event);
                            let _ = CloseHandle(mutex);
                            return None;
                        }
                    } else {
                        if show_existing {
                            let _ = AllowSetForegroundWindow(u32::MAX);
                            let _ = SetEvent(show_event);
                        }
                        let _ = CloseHandle(show_event);
                        let _ = CloseHandle(exit_event);
                        let _ = CloseHandle(mutex);
                        return None;
                    }
                }

                Some(Self {
                    mutex,
                    show_event,
                    exit_event,
                })
            }
        }

        pub fn poll_show_requested(&self) -> bool {
            unsafe { WaitForSingleObject(self.show_event, 0) == WAIT_OBJECT_0 }
        }

        pub fn poll_exit_requested(&self) -> bool {
            unsafe { WaitForSingleObject(self.exit_event, 0) == WAIT_OBJECT_0 }
        }
    }

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = ReleaseMutex(self.mutex);
                let _ = CloseHandle(self.show_event);
                let _ = CloseHandle(self.exit_event);
                let _ = CloseHandle(self.mutex);
            }
        }
    }

    pub fn is_running_as_administrator() -> bool {
        unsafe {
            let mut token = HANDLE::default();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
                return false;
            }
            let mut elev = TOKEN_ELEVATION::default();
            let mut size = 0u32;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut size,
            )
            .is_ok();
            let _ = CloseHandle(token);
            ok && elev.TokenIsElevated != 0
        }
    }

    pub fn restart_as_administrator() -> bool {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let verb = to_wide("runas");
        let file = to_wide(&exe.to_string_lossy());
        let res = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(file.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        (res.0 as isize) > 32
    }

    pub fn open_url(url: &str) {
        let verb = to_wide("open");
        let target = to_wide(url);
        unsafe {
            let _ = ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    pub fn is_startup_enabled() -> bool {
        let path = to_wide(RUN_KEY_PATH);
        let name = to_wide(APP_REG_NAME);
        let mut hkey = HKEY::default();
        unsafe {
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(path.as_ptr()),
                0,
                KEY_READ,
                &mut hkey,
            )
            .is_err()
            {
                return false;
            }
            let mut size = 0u32;
            let exists = RegQueryValueExW(
                hkey,
                PCWSTR(name.as_ptr()),
                None,
                None,
                None,
                Some(&mut size),
            )
            .is_ok()
                && size > 2;
            let _ = RegCloseKey(hkey);
            exists
        }
    }

    pub fn set_startup_enabled(enabled: bool) {
        let path = to_wide(RUN_KEY_PATH);
        let name = to_wide(APP_REG_NAME);
        let mut hkey = HKEY::default();
        unsafe {
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(path.as_ptr()),
                0,
                KEY_SET_VALUE,
                &mut hkey,
            )
            .is_err()
            {
                return;
            }

            // Always clean up old SteelSeriesEngine.ResourceMonitor startup keys during migration.
            for legacy in LEGACY_REG_NAMES {
                let w = to_wide(legacy);
                let _ = RegDeleteValueW(hkey, PCWSTR(w.as_ptr()));
            }

            if enabled {
                if let Ok(exe) = std::env::current_exe() {
                    let cmd = format!("\"{}\" --minimized", exe.to_string_lossy());
                    let wide = to_wide(&cmd);
                    let bytes = std::slice::from_raw_parts(
                        wide.as_ptr().cast::<u8>(),
                        wide.len() * std::mem::size_of::<u16>(),
                    );
                    let _ = RegSetValueExW(hkey, PCWSTR(name.as_ptr()), 0, REG_SZ, Some(bytes));
                }
            } else {
                let _ = RegDeleteValueW(hkey, PCWSTR(name.as_ptr()));
            }

            let _ = RegCloseKey(hkey);
        }
    }

    pub fn run_pawnio_setup() -> PawnIoSetupResult {
        let Some(setup_path) = find_verified_pawnio_setup() else {
            return PawnIoSetupResult::NotInstalled;
        };
        let exit_code = Command::new(setup_path)
            .status()
            .ok()
            .and_then(|s| s.code())
            .unwrap_or(-1);

        if !rusty_engine_telemetry::TelemetryService::is_pawnio_installed() {
            return PawnIoSetupResult::NotInstalled;
        }
        if exit_code == 3010 {
            PawnIoSetupResult::RestartRequired
        } else {
            PawnIoSetupResult::Installed
        }
    }

    /// Reclaims transient GUI working-set memory after closing the editor window to system tray.
    pub fn trim_working_set() {
        unsafe {
            let _ = K32EmptyWorkingSet(GetCurrentProcess());
        }
    }
}

#[cfg(not(windows))]
mod win_impl {
    use super::*;

    pub struct SingleInstanceGuard;
    impl SingleInstanceGuard {
        pub fn try_acquire(_is_elevated: bool, _show_existing: bool) -> Option<Self> {
            Some(Self)
        }
        pub fn poll_show_requested(&self) -> bool {
            false
        }
        pub fn poll_exit_requested(&self) -> bool {
            false
        }
    }
    pub fn is_running_as_administrator() -> bool {
        false
    }
    pub fn restart_as_administrator() -> bool {
        false
    }
    pub fn open_url(_url: &str) {}
    pub fn is_startup_enabled() -> bool {
        false
    }
    pub fn set_startup_enabled(_enabled: bool) {}
    pub fn run_pawnio_setup() -> PawnIoSetupResult {
        PawnIoSetupResult::NotInstalled
    }
    pub fn trim_working_set() {}
}

pub use win_impl::*;
