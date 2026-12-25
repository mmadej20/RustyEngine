//! Windows system helpers: SingleInstanceGuard (with user-accessible DACL), Registry Autostart,
//! Elevated Task Scheduler Autostart (XML + ShellExecuteExW), PawnIO SHA-256 verified setup launcher,
//! Windows theme detection, and working-set RAM trimming.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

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

/// Escapes special XML characters for Windows Task Scheduler XML generation.
pub fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Builds the UTF-16 Task Scheduler XML for elevated logon autostart (`HighestAvailable`, `PT0S`, battery-safe).
pub fn build_elevated_task_xml(exe_path: &str) -> String {
    let exe_xml = escape_xml(exe_path);
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Starts RustyEngine minimized with Administrator privileges (no UAC prompt) for full PawnIO hardware telemetry.</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe_xml}</Command>
      <Arguments>--minimized</Arguments>
    </Exec>
  </Actions>
</Task>"#
    )
}

/// Returns true if `exe` resides under a protected Windows Program Files directory.
/// Prevents creating a `HighestAvailable` logon task pointing to a user-writable folder (LPE guard).
pub fn is_exe_in_protected_install_dir(exe: &Path) -> bool {
    let lower = exe.to_string_lossy().to_ascii_lowercase();
    let mut protected_roots = vec![
        r"c:\program files\".to_string(),
        r"c:\program files (x86)\".to_string(),
    ];
    for var in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
        if let Ok(val) = std::env::var(var)
            && !val.trim().is_empty()
        {
            let mut root = val.trim().to_ascii_lowercase();
            if !root.ends_with('\\') {
                root.push('\\');
            }
            protected_roots.push(root);
        }
    }
    protected_roots.iter().any(|root| lower.starts_with(root))
}

/// Computes lowercase hex SHA-256 of a file.
pub fn compute_file_sha256(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

/// Returns path to `PawnIO_setup.exe` next to our executable if its SHA-256 matches the pinned official hash.
pub fn find_verified_pawnio_setup() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let candidate = exe.parent()?.join(PAWNIO_SETUP_FILENAME);
    let hex = compute_file_sha256(&candidate)?;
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
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::os::windows::ffi::OsStrExt;
    use std::process::Command;
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HLOCAL,
        LocalFree, WAIT_ABANDONED, WAIT_OBJECT_0,
    };
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{
        GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_ELEVATION,
        TOKEN_QUERY, TokenElevation,
    };
    use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_DWORD, REG_SZ, RegCloseKey,
        RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, GetCurrentProcess, GetExitCodeProcess,
        OpenEventW, OpenProcessToken, ReleaseMutex, SetEvent, WaitForSingleObject,
    };
    use windows::Win32::UI::Shell::{
        SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW, ShellExecuteW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, SW_HIDE, SW_SHOWNORMAL,
    };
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

    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    /// RAII wrapper for a `SECURITY_DESCRIPTOR` allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
    struct SharedSecurityAttrs {
        sd: PSECURITY_DESCRIPTOR,
        sa: SECURITY_ATTRIBUTES,
    }

    impl SharedSecurityAttrs {
        /// Grants Administrators + SYSTEM full control and Authenticated Users synchronize/signal rights
        /// at Medium integrity so non-elevated Start Menu shortcuts can signal an elevated tray instance.
        fn new_user_accessible() -> Option<Self> {
            let sddl = to_wide("D:(A;;GA;;;BA)(A;;GA;;;SY)(A;;0x001F0003;;;AU)S:(ML;;NW;;;ME)");
            let mut sd = PSECURITY_DESCRIPTOR::default();
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    PCWSTR(sddl.as_ptr()),
                    SDDL_REVISION_1,
                    &mut sd,
                    None,
                )
                .ok()?;
            }
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0,
                bInheritHandle: false.into(),
            };
            Some(Self { sd, sa })
        }

        fn as_ptr(&self) -> *const SECURITY_ATTRIBUTES {
            &self.sa
        }
    }

    impl Drop for SharedSecurityAttrs {
        fn drop(&mut self) {
            if !self.sd.0.is_null() {
                unsafe {
                    let _ = LocalFree(HLOCAL(self.sd.0));
                }
            }
        }
    }

    /// Must remain on the main thread (Win32 mutexes have thread affinity).
    pub struct SingleInstanceGuard {
        mutex: OwnedHandle,
        show_event: OwnedHandle,
        exit_event: OwnedHandle,
    }

    impl SingleInstanceGuard {
        pub fn try_acquire(is_elevated: bool, show_existing: bool) -> Option<Self> {
            let m_name = to_wide(MUTEX_NAME);
            let s_name = to_wide(SHOW_EVENT_NAME);
            let e_name = to_wide(EXIT_EVENT_NAME);
            let sec = SharedSecurityAttrs::new_user_accessible();
            let sa_ptr = sec.as_ref().map(SharedSecurityAttrs::as_ptr);

            unsafe {
                let mutex = match CreateMutexW(sa_ptr, true, PCWSTR(m_name.as_ptr())) {
                    Ok(h) => OwnedHandle(h),
                    Err(_) if GetLastError() == ERROR_ACCESS_DENIED => {
                        // Existing elevated instance with stricter DACL: signal show_event if accessible.
                        if show_existing
                            && let Ok(ev) =
                                OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(s_name.as_ptr()))
                        {
                            let _ = AllowSetForegroundWindow(u32::MAX);
                            let _ = SetEvent(ev);
                            let _ = CloseHandle(ev);
                        }
                        return None;
                    }
                    Err(_) => return None,
                };

                let already_exists = GetLastError() == ERROR_ALREADY_EXISTS;
                let show_event =
                    OwnedHandle(CreateEventW(sa_ptr, false, false, PCWSTR(s_name.as_ptr())).ok()?);
                let exit_event =
                    OwnedHandle(CreateEventW(sa_ptr, false, false, PCWSTR(e_name.as_ptr())).ok()?);

                if already_exists {
                    if is_elevated {
                        let _ = SetEvent(exit_event.0);
                        let w = WaitForSingleObject(mutex.0, 12_000);
                        if w != WAIT_OBJECT_0 && w != WAIT_ABANDONED {
                            return None;
                        }
                    } else {
                        if show_existing {
                            let _ = AllowSetForegroundWindow(u32::MAX);
                            let _ = SetEvent(show_event.0);
                        }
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
            unsafe { WaitForSingleObject(self.show_event.0, 0) == WAIT_OBJECT_0 }
        }

        pub fn poll_exit_requested(&self) -> bool {
            unsafe { WaitForSingleObject(self.exit_event.0, 0) == WAIT_OBJECT_0 }
        }
    }

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = ReleaseMutex(self.mutex.0);
            }
        }
    }

    pub fn is_running_as_administrator() -> bool {
        unsafe {
            let mut token = HANDLE::default();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
                return false;
            }
            let _guard = OwnedHandle(token);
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

    /// Reads Windows `AppsUseLightTheme` registry preference for `PillTheme::AutoWindows`.
    pub fn is_windows_light_theme() -> bool {
        let path = to_wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        let name = to_wide("AppsUseLightTheme");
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
            let mut kind = windows::Win32::System::Registry::REG_VALUE_TYPE::default();
            let mut val = 0u32;
            let mut size = std::mem::size_of::<u32>() as u32;
            let res = RegQueryValueExW(
                hkey,
                PCWSTR(name.as_ptr()),
                None,
                Some(&mut kind),
                Some((&mut val as *mut u32).cast()),
                Some(&mut size),
            );
            let _ = RegCloseKey(hkey);
            res.is_ok() && kind == REG_DWORD && val != 0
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

    const SCHEDULED_TASK_NAME: &str = "RustyEngine";
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// Returns true if the elevated `RustyEngine` Windows Scheduled Task exists.
    pub fn is_elevated_startup_enabled() -> bool {
        use std::os::windows::process::CommandExt;
        Command::new("schtasks.exe")
            .args(["/Query", "/TN", SCHEDULED_TASK_NAME])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    /// Enables or disables elevated logon autostart via Windows Task Scheduler (`HighestAvailable`).
    /// Uses an explicit random-UUID Task XML file + `ShellExecuteExW` (`SEE_MASK_NOCLOSEPROCESS`)
    /// so we wait for real exit status, never suffer predictable-path TOCTOU, never wipe existing
    /// HKCU Run autostart if UAC is declined, and guard against LPE from user-writable folders.
    pub fn set_elevated_startup_enabled(enabled: bool) -> Result<(), String> {
        use std::os::windows::process::CommandExt;

        if enabled {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            if !is_exe_in_protected_install_dir(&exe) {
                return Err(
                    "Elevated autostart requires RustyEngine to be installed in Program Files (prevents privilege escalation from user-writable folders)."
                        .to_string(),
                );
            }

            let task_xml = build_elevated_task_xml(&exe.to_string_lossy());
            let xml_path = std::env::temp_dir().join(format!(
                "rusty-engine-task-{}.xml",
                uuid::Uuid::new_v4().simple()
            ));
            let utf16_bytes: Vec<u8> = std::iter::once(0xFEFFu16)
                .chain(task_xml.encode_utf16())
                .flat_map(u16::to_le_bytes)
                .collect();

            {
                let mut f = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&xml_path)
                    .map_err(|e| e.to_string())?;
                f.write_all(&utf16_bytes).map_err(|e| e.to_string())?;
                f.sync_all().map_err(|e| e.to_string())?;
            }

            let exit_code = if is_running_as_administrator() {
                Command::new("schtasks.exe")
                    .args([
                        "/Create",
                        "/TN",
                        SCHEDULED_TASK_NAME,
                        "/XML",
                        &xml_path.to_string_lossy(),
                        "/F",
                    ])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output()
                    .ok()
                    .and_then(|o| o.status.code())
                    .map(|c| c as u32)
            } else {
                let args = format!(
                    "/Create /TN \"{}\" /XML \"{}\" /F",
                    SCHEDULED_TASK_NAME,
                    xml_path.to_string_lossy()
                );
                run_elevated_and_wait("schtasks.exe", &args, SW_HIDE)
            };

            let _ = std::fs::remove_file(&xml_path);

            if exit_code == Some(0) {
                // Only clear standard HKCU Run key after elevated task creation succeeds.
                set_startup_enabled(false);
                Ok(())
            } else {
                Err(
                    "Failed to create elevated startup task (UAC declined or insufficient rights)."
                        .to_string(),
                )
            }
        } else {
            let exit_code = if is_running_as_administrator() {
                Command::new("schtasks.exe")
                    .args(["/Delete", "/TN", SCHEDULED_TASK_NAME, "/F"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output()
                    .ok()
                    .and_then(|o| o.status.code())
                    .map(|c| c as u32)
            } else {
                let args = format!("/Delete /TN \"{}\" /F", SCHEDULED_TASK_NAME);
                run_elevated_and_wait("schtasks.exe", &args, SW_HIDE)
            };

            if exit_code == Some(0) || !is_elevated_startup_enabled() {
                Ok(())
            } else {
                Err("Failed to remove elevated startup task.".to_string())
            }
        }
    }

    fn run_elevated_and_wait(
        exe: &str,
        params: &str,
        show: windows::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD,
    ) -> Option<u32> {
        let verb = to_wide("runas");
        let file = to_wide(exe);
        let args = to_wide(params);
        let mut sei = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: if params.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(args.as_ptr())
            },
            nShow: show.0,
            ..Default::default()
        };

        unsafe {
            if ShellExecuteExW(&mut sei).is_err() || sei.hProcess.is_invalid() {
                return None;
            }
            let proc = OwnedHandle(sei.hProcess);
            let wait = WaitForSingleObject(proc.0, 120_000);
            if wait != WAIT_OBJECT_0 {
                return None;
            }
            let mut exit_code = u32::MAX;
            GetExitCodeProcess(proc.0, &mut exit_code).ok()?;
            Some(exit_code)
        }
    }

    pub fn run_pawnio_setup() -> PawnIoSetupResult {
        let Some(setup_path) = find_verified_pawnio_setup() else {
            return PawnIoSetupResult::NotInstalled;
        };
        let setup_str = setup_path.to_string_lossy().to_string();
        let exit_code = if is_running_as_administrator() {
            Command::new(&setup_path)
                .status()
                .ok()
                .and_then(|s| s.code())
                .map(|c| c as u32)
        } else {
            // Use ShellExecuteExW("runas") so requireAdministrator installers never fail with ERROR_ELEVATION_REQUIRED (740).
            run_elevated_and_wait(&setup_str, "", SW_SHOWNORMAL)
        };

        if !rusty_engine_telemetry::TelemetryService::is_pawnio_installed() {
            return PawnIoSetupResult::NotInstalled;
        }
        if exit_code == Some(3010) {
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
    pub fn is_windows_light_theme() -> bool {
        false
    }
    pub fn is_startup_enabled() -> bool {
        false
    }
    pub fn set_startup_enabled(_enabled: bool) {}
    pub fn is_elevated_startup_enabled() -> bool {
        false
    }
    pub fn set_elevated_startup_enabled(_enabled: bool) -> Result<(), String> {
        Ok(())
    }
    pub fn run_pawnio_setup() -> PawnIoSetupResult {
        PawnIoSetupResult::NotInstalled
    }
    pub fn trim_working_set() {}
}

pub use win_impl::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_escape_handles_all_five_xml_entities() {
        assert_eq!(
            escape_xml(r#"C:\Apps\A&B<'test'>"Rusty""#),
            r#"C:\Apps\A&amp;B&lt;&apos;test&apos;&gt;&quot;Rusty&quot;"#
        );
    }

    #[test]
    fn task_xml_sets_unlimited_runtime_and_battery_safe_flags() {
        let xml = build_elevated_task_xml(r"C:\Program Files\RustyEngine\RustyEngine.exe");
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml.contains("<LogonType>InteractiveToken</LogonType>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml.contains(r"<Command>C:\Program Files\RustyEngine\RustyEngine.exe</Command>"));
    }

    #[test]
    fn protected_install_dir_rejects_user_writable_paths() {
        assert!(is_exe_in_protected_install_dir(Path::new(
            r"C:\Program Files\RustyEngine\RustyEngine.exe"
        )));
        assert!(!is_exe_in_protected_install_dir(Path::new(
            r"C:\Users\Alice\Downloads\RustyEngine\RustyEngine.exe"
        )));
    }
}
