# RustyEngine Architecture

RustyEngine is designed from the ground up as a **minimal-RAM, zero-runtime-overhead Windows desktop monitor** written in Rust (edition 2024).

---

## Cargo Workspace Layout

```text
crates/
├── rusty-engine-core/         # Pure platform-independent domain models, config v2->v3 migration,
│                              # localization (en/cs/de/pl/uk), 1-bit OLED canvas/font/icons/layouts,
│                              # GameSense HTTP client (RUSTY_ENGINE), screen scheduler
├── rusty-engine-peripherals/  # Extensible wireless peripheral engine: native Win32 HID transport,
│                              # persistent anti-sleep cache, Tier 0/1/2 protocol drivers
├── rusty-engine-telemetry/    # PC hardware telemetry: dynamic NVIDIA NVML / Intel IGCL, native PawnIO client
│                              # (AMD Zen 5 1Ah / Intel), HWiNFO64 SHM fallback, native NVMe/battery
├── rusty-engine-app/          # Windows tray daemon, Floating Pill Widget (Win32 Layered Window +
│                              # tiny-skia + ab_glyph), on-demand egui settings editor, Task Scheduler
└── rusty-engine-probe/        # Standalone CLI diagnostic tool (--list, --watch, --dump, --sensors)
```

---

## Memory Budget & UI Architecture

A primary engineering goal of RustyEngine is maintaining a **~5–13 MB idle RAM footprint** in the System Tray (compared to 80–250 MB typical for .NET/WPF or Electron/WebView2 apps):

1. **Background Tray Daemon (`rusty-engine-app/src/main.rs`)**
   - Owns the Windows System Tray (`tray-icon` + `muda`), background peripheral polling thread, telemetry/OLED scheduler thread, and Floating Pill window thread.
   - Performs zero continuous GPU allocations.
2. **On-Demand `egui` Editor (`rusty-engine-app/src/gui.rs` + `ipc.rs`)**
   - The configuration & OLED layout editor is launched as a **short-lived child process** (`RustyEngine.exe --editor`) communicating with the tray daemon over an authenticated `127.0.0.1` loopback IPC channel.
   - When closed to tray, the child process exits completely, guaranteeing **100% GPU/OpenGL driver memory release** back to Windows, unlimited re-open cycles (never hitting `winit`'s single-`EventLoop`-per-process restriction), and zero starvation of tray or `SingleInstanceGuard` events.
3. **Floating Pill Widget (`pill_renderer.rs` + `pill_window.rs`)**
   - Rendered using CPU-based software vector rasterization (`tiny-skia` + `ab_glyph`) into a premultiplied BGRA8888 buffer and presented via Win32 `UpdateLayeredWindow` (`AC_SRC_ALPHA`).
   - **Strictly event-driven** (`MsgWaitForMultipleObjects` + atomic revision counter): redraws occur only when battery %, charging state, DPI, pill settings, or Windows settings change (~0.5 MB memory, ~0% CPU/GPU while idle).
   - Created with `WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE` with multi-monitor magnetic snapping (`MonitorFromWindow`) so it floats cleanly without appearing in `Alt+Tab` or stealing focus from games.

---

## Peripheral Engine & Anti-Sleep Cache

### Extensible Driver Trait (`PeripheralDriver`)

Every wireless protocol implements a clean module in `rusty-engine-peripherals` producing unified `PeripheralState` structs (`kind`, `connection`, `status`, `capabilities`, `battery`, `dpi`). The Floating Pill Widget, System Tray menu, and SteelSeries OLED engine consume `PeripheralState` agnostically, automatically supporting any number of mice, headsets, keyboards, and controllers.

### Safe Shared HID Transport (`hid_transport.rs`)

- Opens Windows HID paths via `CreateFileW` with `FILE_SHARE_READ | FILE_SHARE_WRITE` and `FILE_FLAG_OVERLAPPED` (always issuing `CancelIoEx` + blocking `GetOverlappedResult` on timeout/error) so timeouts never block worker threads and vendor apps (e.g., SteelSeries GG) keep working seamlessly.
- Keeps persistent open handles for high-polling 8K receivers (Incott G23 V2 Pro) so Windows `hidclass.sys` queues 100% of passive `0x09` battery/DPI reports between polls.

### Persistent Anti-Sleep Cache (`cache.rs`)

Wireless gaming mice frequently stop answering queries or report `0%` once they enter deep sleep:

- Every valid live reading (`1..=100%` and valid DPI) is cached in RAM and persisted to `%AppData%\RustyEngine\peripheral_cache.json`.
- If a connected dongle reports `0%` or times out while idle, the device transitions to `DeviceStatus::Asleep`, retains its cached percentage and DPI, and optionally dims its segment on the Floating Pill rather than showing `0%` or `??%`.

---

## PC Hardware Telemetry Pipeline

1. **NVIDIA GPUs (`nvml.rs`)**
   - Dynamically loads `C:\Windows\System32\nvml.dll` at runtime (gracefully skipped on non-NVIDIA systems) and caches all symbol pointers once at startup.
   - Filters out the Blackwell (RTX 50-series) locked `255°C` (`0xFF00`) HotSpot reading automatically.
   - Prioritizes discrete NVIDIA GPUs over integrated Radeon/Intel GPUs when GPU selection is set to `Auto`.
2. **Intel GPUs (`igcl.rs`, `perf_counters.rs`)**
   - Loads `C:\Windows\System32\ControlLib.dll` (Intel Graphics Control Library, installed by the graphics driver) at runtime, without admin rights. Load and power come from activity and energy counters, so they appear with the second sample.
   - Video memory in use comes from the Windows `GPU Adapter Memory` performance counter and the total from DXGI, matched by adapter LUID.
   - Reopens the library after a graphics driver update while the app is running.
3. **AMD Ryzen and Intel Core CPUs via PawnIO (`pawnio.rs`)**
   - Communicates directly with the official signed **PawnIO** kernel driver (`PawnIOLib.dll` loaded from trusted absolute install paths) and the bundled official signed `pawnio\AMDFamily17.bin` or `pawnio\IntelMSR.bin` module, chosen by CPUID vendor, without ever loading unsigned WinRing0 drivers.
   - Supports AMD Ryzen Family `17h–1Ah` (including **Ryzen 5 9600X Zen 5 / Granite Ridge `0x1A44`**) via SMN (`0x00059800` `THM_TCON_CUR_TMP`) and RAPL MSRs (`0xC0010299` / `0xC001029B`), strictly synchronized with `Global\Access_PCI` (aborting SMN reads if the mutex cannot be acquired so HWiNFO64 / Ryzen Master never collide).
   - Supports Intel Core via MSRs only: package temperature is the limit in `0x1A2` minus the readout in `0x1B1`, package power comes from the RAPL counter `0x611` with the unit in `0x606`.
4. **Motherboards & Native Sensors (`hwinfo_shm.rs`, `windows_native.rs`)**
   - Bounds-checked **HWiNFO64 Shared Memory** reader (`Global\HWiNFO_SENS_SM2`, synchronized with `Global\HWiNFO_SM2_MUTEX` + `VirtualQuery`) provides motherboard, SuperIO fan, and GPU hot spot sensors when HWiNFO64 is running, and CPU temperature and power when PawnIO has none.
   - User-mode Windows APIs for NVMe/SATA SMART temperatures, CPU utilization, RAM, network counters, and laptop battery.

---

## Startup, Elevation & Migration

### Native Elevated Autostart (`windows_sys.rs`)

- **Standard Mode**: Stores `"<exe>" --minimized` under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
- **Elevated Administrator Mode**: Registers a Windows Scheduled Task named `RustyEngine` via UTF-16LE Task Scheduler XML with:
  - `<LogonTrigger>` (interactive user logon)
  - `<LogonType>InteractiveToken</LogonType>` & `<RunLevel>HighestAvailable</RunLevel>` (runs elevated in the user's desktop session with **no UAC prompt**)
  - `<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>` (never killed after 72 hours)
  - `<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>` & `<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>` (safe on laptops)
- Enabling one startup mode automatically clears the other to prevent duplicate launches.

### Config Migration (v2 → v3)

On first launch, if `%AppData%\RustyEngine\config.json` does not exist but `%AppData%\SteelSeriesEngine.ResourceMonitor\config.json` does, `ConfigService` copies and upgrades the legacy configuration to schema v3 automatically while preserving all user OLED screens, slots, language preference, and refresh settings.

## In-App Updater & Ed25519 Release Verification

RustyEngine includes a zero-idle-RAM in-app updater powered by **GitHub Releases** and native **Windows WinHTTP** (Schannel TLS 1.2/1.3, automatic system proxy):

- **Strict URL Allowlist**: Every request and HTTP 3xx redirect hop is validated manually (`WINHTTP_OPTION_REDIRECT_POLICY_NEVER`) against `https://` + `api.github.com`, `github.com`, `objects.githubusercontent.com`, and `release-assets.githubusercontent.com`.
- **Integrity, Authenticity & Anti-Rollback (Fail-Closed)**:
  - Every release asset filename is strictly bound to the checked SemVer version (`RustyEngine-{ver}-win-x64-setup.exe` / `-portable.zip`) so a newer tag cannot replay an older signed binary.
  - `SHA256SUMS.txt` verification is mandatory before launching any installer or extracting a portable archive.
  - When `RUSTY_ENGINE_RELEASE_PUBKEY` (64 hex chars) is embedded at build time (via GitHub Actions repository variable `RELEASE_SIGNING_PUBLIC_KEY`), strict Ed25519 verification (`verify_strict`) of `SHA256SUMS.txt.sig` is mandatory.
- **Privilege-Safe Upgrade Modes**:
  - **Installed (Inno Setup 6)**: Detects per-machine (`HKLM`) vs per-user (`HKCU`) installs. When running non-elevated under Program Files, elevates our own protected `RustyEngine.exe --apply-per-machine-update` so downloading, verification, and staging happen strictly above the UAC boundary inside an admin-only DACL `%SystemRoot%\Temp` directory (`D:P(A;OICI;GA;;;BA)(A;OICI;GA;;;SY)`). Runs `/VERYSILENT /RELAUNCHAFTERUPDATE` (or `/RELAUNCHELEVATED` when already elevated), waits gracefully for `Local\RustyEngine`, preserves tasks/config, and relaunches minimized.
  - **Portable ZIP**: Extracts only allowlisted release files with Zip-Slip, Windows reserved-name, symlink, entry-count, and size guards, launches the staged `RustyEngine.exe --apply-portable-update`, swaps allowlisted files via same-volume `.new`/`.old` atomic rename with rollback protection (relaunching the previous binary on failure), and cleans up the staging directory on relaunch.
- **Enabling Ed25519 Signing on GitHub Actions**:
  1. Run `rusty-engine-probe --keygen-release` locally on a trusted machine.
  2. Save the private key as GitHub Actions Secret `RELEASE_SIGNING_PRIVATE_KEY`.
  3. Save the public key as GitHub Actions Variable `RELEASE_SIGNING_PUBLIC_KEY`.
  4. Future `v*` release tags embed the public key into `RustyEngine.exe` and sign `SHA256SUMS.txt` inside the isolated tag-only `release` job (never exposing the private key to build steps or pull requests).

