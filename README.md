# RustyEngine

A lightweight, **100% native Rust** Windows desktop application (formerly `SteelSeriesEngine.ResourceMonitor`) with System Tray support, a **Floating Pill Widget** for wireless peripheral battery & live mouse DPI, broad **USB HID / Bluetooth / Controller** device telemetry, PC hardware monitoring, and customizable 1-bit OLED layouts for SteelSeries devices via the SteelSeries GG (GameSense) API.

## Highlights

- **Ultra-Low Memory Footprint (~5–13 MB RAM in background)**:
  - Pure native Rust daemon with System Tray and on-demand **`egui`** editor window (destroys the GUI/GPU context and trims working set when closed to tray — no .NET Runtime, no Electron, no WebView2).
- **Floating Pill Widget (`Win32 Layered Window` + `tiny-skia`)**:
  - Event-driven software-rendered rounded capsule (~0.5 MB RAM, 0% CPU/GPU idle, `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE` — never appears in `Alt+Tab` and never steals game focus).
  - Displays live **mouse battery + live DPI** (with brief highlight on DPI switch), **headset battery**, **wireless keyboards** (including split BLE/ZMK keyboards), and **game controllers** — dynamically scales to any number of connected devices.
  - Drag & snap to screen edges, lock position, click-through mode, opacity, scale, horizontal/vertical orientation, and custom device aliases.
- **Wireless Peripheral Battery & DPI Engine (`rusty-engine-peripherals`)**:
  - **Priority devices**:
    - **SteelSeries Arctis Nova 5 / 5X** (2.4 GHz dongle `1038:2232` / `2253`, plus full Arctis/Nova/Aerox/Apex family) — safe read-only coexistence with SteelSeries GG.
    - **Incott G23 V2 Pro** (2.4 GHz 1K/2K/8K dongle `093A:522C` & USB cable `093A:622C`) — live battery, charging, **live PAW3950/PAW3395 DPI** & polling rate directly via Windows HID (no external DLL or vendor software needed), optional Li-ion discharge curve calibration, and **persistent RAM + disk sleep cache** (never shows `0%` or `??%` when the mouse sleeps!).
  - **Universal Tier 0 (Windows native)**:
    - **Bluetooth PnP** (connected-only filter — no stale Windows disconnected cache) & **Bluetooth LE GATT Battery Service (`0x180F` / `0x2A19`)** for wireless headphones, TWS earbuds, Bluetooth mice, Bluetooth/BLE keyboards (Keychron, NuPhy, Logitech MX, Apple Magic Keyboard, ZMK split keyboards), and controllers.
    - **Game Controllers**: Xbox Wireless (XInput + Bluetooth), Sony DualSense / DualSense Edge / DualShock 4, Nintendo Switch Pro / Joy-Con.
    - **Standard USB HID Battery Strength** fallback.
  - **Community 2.4 GHz Protocols**: Logitech HID++ 2.0 (with live DPI `0x2201`), Razer HID (with live DPI), Corsair Bragi/SLIPSTREAM, HyperX, ASUS ROG, CompX (Pulsar, Lamzu, WLMouse, Scyrox, Glorious, Endgame Gear, MCHOSE/AULA keyboards), Rongyuan (Attack Shark, AJAZZ, Akko), Xenta (passive broadcast), SONiX keyboards.
- **PC Hardware Telemetry (`rusty-engine-telemetry`)**:
  - **NVIDIA GPUs (including RTX 5060 Ti 16GB / Blackwell)** via dynamic `nvml.dll` loading (no admin rights required, automatic Blackwell HotSpot lock `255°C` filter, automatic discrete GPU priority over integrated Radeon/Intel GPUs).
  - **AMD Ryzen (including Ryzen 5 9600X Zen 5 / Family `1Ah`) & Intel CPUs** via the official signed **PawnIO** driver (zero WinRing0, zero Windows Defender false positives) + optional **HWiNFO64 Shared Memory** fallback.
  - Native Windows user-mode NVMe/SATA drive temperatures, CPU load, RAM, network throughput (with virtual filter cleanup), and laptop battery.
- **SteelSeries OLED Engine (`RUSTY_ENGINE`)**:
  - 6 crisp 1-bit bitmap layouts (`Two Lines`, `Three Lines`, `2×2 Grid`, `Progress Bars`, `Sparkline`, `Hero / Clock`), 1:1 live preview, OLED Pixel Shift, temperature alerts, and new peripheral battery / mouse DPI metrics & 7×7 icons.
- **Languages**: English, Polish (`Polski`), and Ukrainian (`Українська`) switched live without restarting.
- **Seamless Migration from v1.x**: Automatically migrates `%AppData%\SteelSeriesEngine.ResourceMonitor\config.json` to `%AppData%\RustyEngine\config.json` (schema v3) and cleans up legacy startup registry keys.

## Download & Installation

Download from the [Releases](https://github.com/mmadej20/RustyEngine/releases) page:

- **`RustyEngine-<version>-win-x64-setup.exe`** — Windows installer (Inno Setup 6, EN/PL/UK, per-user or per-machine, optional autostart and conditional official `PawnIO_setup.exe` install).
- **`RustyEngine-<version>-win-x64-portable.zip`** — portable archive (no installation required).
- **`SHA256SUMS.txt`** — SHA-256 checksums.

## Diagnostic CLI (`rusty-engine-probe`)

```powershell
# List all detected wireless peripherals (HID / Bluetooth / Controllers)
rusty-engine-probe.exe --list

# Continuously watch live battery & mouse DPI (including sleep-cache behavior)
rusty-engine-probe.exe --watch

# Print anonymized HID / peripheral diagnostic report (useful for GitHub device requests)
rusty-engine-probe.exe --dump

# Check live PC telemetry (Ryzen/Intel PawnIO, NVIDIA NVML, RAM, NVMe)
rusty-engine-probe.exe --sensors
```

## Building from Source

```powershell
# Run all unit & E2E tests
cargo test --workspace

# Run the desktop app
cargo run --bin RustyEngine

# Build Windows Installer + Portable ZIP + SHA256SUMS.txt
powershell -ExecutionPolicy Bypass -File scripts/package.ps1
```

## Legacy .NET 10 / WPF Version

The final C#/.NET 10 version is preserved under the `legacy-dotnet` branch and `v1.1.0-dotnet` tag.

## License & Third-Party Notices

MIT License — see [LICENSE.txt](LICENSE.txt) and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
