# RustyEngine

A lightweight, **100% native Rust** Windows desktop application (formerly `SteelSeriesEngine.ResourceMonitor`) with System Tray integration, an ultra-lightweight **Floating Pill Widget** for wireless peripheral battery & live mouse DPI, broad **USB HID / Bluetooth / Game Controller** battery telemetry, PC hardware monitoring, and customizable 1-bit OLED layouts for SteelSeries devices via the SteelSeries GG (GameSense) API.

## Highlights

- **Ultra-Low Memory Footprint (~5–13 MB RAM idle in System Tray)**
  - Pure native Rust daemon with no .NET Runtime, no Electron, and no WebView2.
  - On-demand **`egui`** settings & layout editor launched as a short-lived child process (`--editor`): closing to tray exits the GUI process completely, returning 100% of OpenGL/GUI RAM to Windows immediately.
- **Floating Pill Widget (`Win32 Layered Window` + `tiny-skia`)**, off by default: turn it on in the tray menu or on the editor's pill widget tab
  - Event-driven software-rendered rounded capsule (~0.5 MB RAM, ~0% CPU/GPU while idle).
  - Uses `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE` so it never appears in `Alt+Tab` and never steals focus from fullscreen or borderless games.
  - Displays live **mouse battery + live DPI** (with brief accent highlight on DPI changes), **headset battery**, **wireless keyboards** (including split BLE/ZMK keyboards), and **game controllers** — dynamically scaling from 1 to N connected devices.
  - Supports multi-monitor drag-and-snap to screen edges, position lock, click-through mode, opacity, UI scale, horizontal/vertical orientation, Dark / Light / Auto (Windows) themes, and custom short device aliases.
- **Wireless Peripheral Battery & DPI Engine (`rusty-engine-peripherals`)**
  - **Priority Devices**:
    - **SteelSeries Arctis Nova 5 / 5X** (`1038:2232` / `2253`, plus full Arctis / Nova / Aerox / Apex family) — safe read-only coexistence with SteelSeries GG.
    - **Incott G23 V2 Pro** (2.4 GHz 1K/2K/8K dongle `093A:522C` and USB cable `093A:622C`) — persistent HID input listener for live battery, charging status, **live PAW3950/PAW3395 DPI**, and polling rate directly over Windows HID (no vendor software or external DLL required), with optional Li-ion discharge calibration and a **persistent RAM + disk sleep cache** (never flashes `0%` or `??%` when the mouse enters sleep mode).
  - **Universal Native Windows Protocols (Tier 0)**:
    - **Bluetooth Classic / PnP** (strictly filtered to currently connected devices) and **Bluetooth LE GATT Battery Service (`0x180F` / `0x2A19`)** for wireless headphones, TWS earbuds, Bluetooth mice, Bluetooth/BLE keyboards (Keychron, NuPhy, Logitech MX, Apple Magic Keyboard, ZMK split keyboards), and controllers.
    - **Game Controllers**: Xbox Wireless (XInput + Bluetooth), Sony DualSense / DualSense Edge / DualShock 4, Nintendo Switch Pro / Joy-Con.
    - **Standard USB HID Battery Strength** fallback.
  - **Community 2.4 GHz Protocols**: Logitech HID++ 2.0 (with live DPI `0x2201`), Razer HID (with live DPI), Corsair Bragi/SLIPSTREAM, HyperX, ASUS ROG, CompX (Pulsar, Lamzu, WLMouse, Scyrox, Glorious, Endgame Gear, MCHOSE/AULA keyboards), Rongyuan (Attack Shark, AJAZZ, Akko), Xenta (passive broadcast), and SONiX keyboards.
  - See [docs/SUPPORTED_DEVICES.md](docs/SUPPORTED_DEVICES.md) for the full compatibility catalog.
- **PC Hardware Telemetry (`rusty-engine-telemetry`)**
  - **NVIDIA GPUs (including RTX 50-series / Blackwell such as RTX 5060 Ti 16GB)** via dynamic `nvml.dll` loading (no admin privileges required, automatic Blackwell `255°C` HotSpot lock filter, automatic discrete GPU priority over integrated Radeon/Intel GPUs).
  - **Intel GPUs (Arc, Iris, UHD)** via the driver's own `ControlLib.dll` (no admin privileges required): load, temperature, video memory, power, and fan speed.
  - **AMD Ryzen CPUs (including Ryzen 5 9600X Zen 5 / Family `1Ah`)** via the official signed **PawnIO** driver + bundled official `AMDFamily17.bin` module (zero WinRing0, zero Windows Defender false positives).
  - **Intel Core CPUs** via the same driver + bundled official `IntelMSR.bin` module: package temperature and power.
  - Bounds-checked **HWiNFO64 Shared Memory** support for motherboards, SuperIO fans, the GPU hot spot, and as a fallback for the CPU.
  - Native Windows user-mode NVMe/SATA drive temperatures, CPU utilization, RAM usage, network throughput (with virtual interface filtering), and laptop battery telemetry.
- **SteelSeries OLED Engine (`RUSTY_ENGINE`)**
  - 6 crisp 1-bit bitmap layouts (`Two Lines`, `Three Lines`, `2×2 Grid`, `Progress Bars`, `Sparkline`, `Hero / Clock`), 1:1 live preview, OLED Pixel Shift anti-burn-in, temperature alerts, and dedicated peripheral battery / mouse DPI metrics & 7×7 pixel icons.
  - Named presets of all display settings (create, choose, update, rename, delete), plus JSON export / import.
- **Native Autostart (Standard or Elevated Administrator)**
  - Supports both standard per-user autostart (`HKCU\...\Run`) and **native Elevated Autostart via Windows Task Scheduler** (`ONLOGON`, `HighestAvailable`, `InteractiveToken`, no 72-hour timeout, works on battery).
- **Multi-Language Interface**: English (default), Czech (`Čeština`), German (`Deutsch`), Polish (`Polski`), and Ukrainian (`Українська`), switchable live without restarting.
- **Seamless Migration from v1.x**: Automatically migrates `%AppData%\SteelSeriesEngine.ResourceMonitor\config.json` to `%AppData%\RustyEngine\config.json` (schema v3) and cleans up legacy startup registry entries.

## Autostart & Administrator Elevation

RustyEngine offers two startup modes (configurable both in the Windows installer and inside **Settings**):

| Mode | Mechanism | UAC Prompt on Login | Interactive Tray & Floating Pill | Full PawnIO CPU Sensors |
| :--- | :--- | :--- | :--- | :--- |
| **Standard User** | `HKCU\...\Run` | None | Yes | Requires optional elevation or HWiNFO64 SHM |
| **As Administrator (Recommended for CPU sensors)** | Windows Task Scheduler (`RustyEngine` task: `ONLOGON` + `HighestAvailable` + `InteractiveToken` + `ExecutionTimeLimit=PT0S`) | **None** | **Yes** | **Yes (out of the box)** |

> **Why Windows Task Scheduler instead of a Windows Service?**
> Windows Services run in isolated **Session 0**, which cannot display a System Tray icon, render a Floating Pill overlay, or cleanly interact with user-session Desktop/GameSense handles. A `HighestAvailable` interactive logon task gives RustyEngine full administrator privileges for PawnIO CPU sensors immediately at login without any UAC prompt, while keeping full native desktop integration.

### Command-Line Flags

```powershell
# Start minimized directly to the System Tray (used by autostart)
RustyEngine.exe --minimized

# Register the elevated Windows Task Scheduler logon task (prompts UAC once if not elevated)
RustyEngine.exe --install-elevated-task

# Remove the elevated Windows Task Scheduler logon task
RustyEngine.exe --remove-elevated-task
```

## Download & Installation

Download the latest release from the [Releases](https://github.com/mmadej20/RustyEngine/releases) page:

- **`RustyEngine-<version>-win-x64-setup.exe`** — Native Windows installer (Inno Setup 6, English / Czech / German / Polish / Ukrainian UI, per-user or per-machine install, Standard or Administrator Task Scheduler autostart, and optional official `PawnIO_setup.exe` installation).
- **`RustyEngine-<version>-win-x64-portable.zip`** — Standalone portable archive (no installation required).
- **`SHA256SUMS.txt`** — SHA-256 checksums for release verification.

## Diagnostic CLI (`rusty-engine-probe`)

`rusty-engine-probe.exe` is included in both the installer and portable package for quick hardware troubleshooting and community device requests:

```powershell
# List all detected wireless peripherals (USB HID / Bluetooth / Game Controllers)
rusty-engine-probe.exe --list

# Continuously watch live battery & mouse DPI (including sleep-cache state)
rusty-engine-probe.exe --watch

# Print an anonymized HID & peripheral diagnostic report (attach to GitHub device requests)
rusty-engine-probe.exe --dump

# Check live PC telemetry (Ryzen / Intel Core PawnIO, NVIDIA NVML, Intel Arc, RAM, NVMe)
rusty-engine-probe.exe --sensors

# Machine-readable JSON output (combine with --list or --sensors)
rusty-engine-probe.exe --list --json

# Generate an Ed25519 keypair for signed GitHub Releases (Phase 5 updater verification)
rusty-engine-probe.exe --keygen-release
```

## In-App Updater

RustyEngine checks GitHub Releases automatically every 24 hours (configurable under **Settings → Application Updates** or via the system tray menu) using native Windows **WinHTTP** (0 bytes idle RAM). Every download is verified against `SHA256SUMS.txt` (and strict **Ed25519** signature verification via `SHA256SUMS.txt.sig` when `RELEASE_SIGNING_PUBLIC_KEY` is configured in CI) and upgrades seamlessly for both **Inno Setup** installations and **Portable ZIP** folders.

## Documentation

- [Supported Devices & Protocols](docs/SUPPORTED_DEVICES.md) — Tier 0 / Tier 1 / Tier 2 wireless peripheral matrix and how to request support for new hardware.
- [Architecture & Design](docs/ARCHITECTURE.md) — Cargo workspace crates, RAM optimization strategy, anti-sleep cache, telemetry pipeline, elevation model, and Ed25519 updater design.
- [Third-Party Notices](THIRD_PARTY_NOTICES.md) — License details and clean-room protocol references.

## Building from Source

Requires Rust 1.85+ (edition 2024) on Windows x64 (MSVC toolchain) and optionally Inno Setup 6 (`ISCC.exe`) for building the installer:

```powershell
# Verify formatting, lints, and unit tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets
cargo test --workspace

# Run the desktop application
cargo run --bin RustyEngine

# Build release binaries, Windows Installer, Portable ZIP, and SHA256SUMS.txt
powershell -ExecutionPolicy Bypass -File scripts/package.ps1
```

## Legacy .NET 10 / WPF Version

The final C#/.NET 10 version (`SteelSeriesEngine.ResourceMonitor`) is archived on the `legacy-dotnet` branch and tagged as `v1.1.0-dotnet`.

## Contributors

- [mmadej20](https://github.com/mmadej20) — author and maintainer
- [TonoSmono](https://github.com/TonoSmono) — language switching (Ukrainian, English, Polish), PawnIO setup help and bug fixes in .NET 1.1.0; Intel CPU and GPU sensors, presets, undo, German and Czech, editor and OLED fixes in 2.2.0

## License

MIT License — see [LICENSE.txt](LICENSE.txt) and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
