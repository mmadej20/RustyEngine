# Supported Wireless Devices & Protocols

RustyEngine uses a modular, read-only peripheral engine (`rusty-engine-peripherals`) that combines **universal Windows native APIs** (Bluetooth, BLE GATT, XInput, USB HID Battery Strength) with **dedicated 2.4 GHz USB HID protocol drivers** for gaming mice, headsets, wireless keyboards, and game controllers.

All USB HID drivers open interfaces with `FILE_SHARE_READ | FILE_SHARE_WRITE` so RustyEngine coexists safely alongside official vendor software (such as SteelSeries GG, Logitech G HUB, or Razer Synapse).

---

## Tier 0 — Universal Native Windows Support

Devices in Tier 0 work out of the box without needing hardcoded USB VID/PID entries:

| Category | Transport / Standard | Examples | Capabilities |
| :--- | :--- | :--- | :--- |
| **Bluetooth Classic / PnP** | Windows PnP `DEVPKEY_Bluetooth_Battery` (strictly filtered to currently connected devices) | Sony WH-1000XM4/XM5, Bose QC/NC, AirPods, Marshall, JBL, Bluetooth headsets, mice & keyboards | Battery % |
| **Bluetooth LE (BLE GATT)** | Bluetooth SIG Battery Service (`0x180F` / `0x2A19`), multi-instance support | Keychron, NuPhy, Logitech MX Keys / MX Master, Apple Magic Keyboard, ZMK / QMK BLE split keyboards (`L` / `R`), TWS earbuds | Battery % (single or dual `L`/`R` parts) |
| **Xbox Controllers** | XInput (`XInputGetBatteryInformation`) & Bluetooth | Xbox One, Xbox Series X\|S, Elite Series 2 | Battery % / level + Wired/Wireless status |
| **PlayStation Controllers** | USB & Bluetooth HID (`054C:0CE6`, `0DF2`, `05C4`, `09CC`) | Sony DualSense, DualSense Edge, DualShock 4 | Battery % + Charging status |
| **Nintendo Controllers** | USB & Bluetooth HID (`057E:2009`, `2006`, `2007`) | Nintendo Switch Pro Controller, Joy-Con (L/R) | Battery % + Charging status |
| **Standard HID Battery** | USB HID Battery Strength usage (`0x06:0x20`, `0x85:0x65`) | Standards-compliant wireless mice, keyboards & UPS peripherals | Battery % |

---

## Tier 1 — Priority First-Class Devices

These devices receive first-class support, dedicated protocol testing, live DPI telemetry (where supported), and persistent anti-sleep caching:

### SteelSeries Arctis Nova 5 / 5X & SteelSeries Family (`VID 0x1038`)

| Device Family | VID:PID / Interface | Capabilities | Notes |
| :--- | :--- | :--- | :--- |
| **Arctis Nova 5 / 5X** | `1038:2232`, `1038:2253` (`FFC0:0001`, Interface 3) | Battery %, Charging, Online/Offline | Output report `[0x00, 0xB0, ...]`; skips async GG frames safely. |
| **Arctis Nova 7 / 7X / 7P / Pro Wireless / Arctis 7 / 9 / Pro** | `1038:*` (SteelSeries headset PIDs) | Battery %, Charging, Online/Offline | Read-only polling; coexists with SteelSeries GG. |
| **SteelSeries Wireless Mice** (Aerox 3/5/9, Prime Wireless, Rival 3/650) | `1038:*` | Battery %, Charging | Direct USB HID query. |

### Incott G23 V2 Pro (`VID 0x093A`)

| Connection Mode | VID:PID / Interface | Capabilities | Notes |
| :--- | :--- | :--- | :--- |
| **2.4 GHz Dongle (1K / 2K / 8K)** | `093A:522C` (`FF05:0001`, Report ID `0x09`) | Battery %, Charging, **Live PAW3950/PAW3395 DPI (X/Y)**, DPI Stage, Polling Rate | On 8K receivers, parses live pushed Input Report `0x09` rather than stale `0x89` dongle cache. |
| **USB Wired Cable** | `093A:622C` (`FF05:0001`, Report ID `0x09`) | Battery %, Charging, **Live DPI**, Polling Rate | Queries `0x09 0x8F` (model/receiver/sensor) and `0x09 0x89`. |

- **Anti-Sleep Persistent Cache**: When the mouse enters sleep mode, the dongle stops pushing reports or returns `0%`. RustyEngine detects `DeviceStatus::Asleep` and preserves the last valid battery percentage and DPI in both RAM and `%AppData%\RustyEngine\peripheral_cache.json` — it never flashes `0%` or `??%`.
- **Optional Li-ion Calibration**: Supports optional piecewise Li-ion voltage/percentage curve smoothing for more accurate discharge reporting.

---

## Tier 2 — Community 2.4 GHz USB HID Protocols

| Vendor / OEM Family | Protocol | Supported Brands & Models | Capabilities |
| :--- | :--- | :--- | :--- |
| **Logitech** (`0x046D`) | HID++ 2.0 (Unified Battery `0x1004`, Battery Status `0x1000`, Adjustable DPI `0x2201`) | G Pro X Superlight / 2, G502 X, G305, MX Master 3/3S, G915, G733, Pro X 2 Lightspeed (Bolt / Unifying / Lightspeed) | Battery %, Charging, **Live DPI** (mice) |
| **Razer** (`0x1532`) | Razer HID Feature Report (`0x07:0x80` battery, `0x07:0x84` charging, `0x04:0x85` DPI) | Viper V2/V3 Pro, DeathAdder V3 Pro, Basilisk V3 Pro, BlackShark V2 Pro, BlackWidow V4/V3 Mini | Battery %, Charging, **Live DPI** (mice) |
| **Corsair** (`0x1B1C`) | Bragi / SLIPSTREAM HID | Dark Core, Harpoon, Nightsabre, Virtuoso, HS80, K70/K65 Wireless | Battery %, Charging |
| **HyperX** (`0x0951`, `0x03F0`) | HyperX Wireless HID | Cloud II Wireless, Cloud III Wireless, Cloud Alpha Wireless, Pulsefire Haste Wireless | Battery %, Charging |
| **ASUS ROG** (`0x0B05`) | ROG Omni / Wireless HID | Harpe Ace, Keris, Gladius III, Chakram, Azoth, Falchion, Delta S Wireless | Battery %, Charging |
| **CompX OEM** (`0x25A7`, `0x3710`, `0x1EA7`, etc.) | CompX 2.4 GHz HID | Pulsar (X2/Xlite), Lamzu (Atlantis/Thorn/Maya), WLMouse (Beast X), Scyrox, Glorious, Endgame Gear, MCHOSE / AULA wireless keyboards | Battery %, Charging |
| **Rongyuan OEM** (`0x1915`, `0x3554`, etc.) | Rongyuan 2.4 GHz HID | Attack Shark, AJAZZ, Akko / MonsGeek, Darmoshark, VGN / VXE | Battery %, Charging |
| **Xenta OEM** | Passive Input Report Broadcast | Various 2.4 GHz budget wireless mice & headsets | Battery % (passive listener) |
| **SONiX** (`0x0C45`, `0x320F`) | SONiX Wireless Keyboard HID | Keychron 2.4 GHz, Royal Kludge, Epomaker, Redragon wireless keyboards | Battery %, Charging |

---

## Requesting Support for a New Device

If your wireless mouse, headset, keyboard, or controller is not yet detected:

1. Connect the device (via 2.4 GHz dongle, USB, or Bluetooth).
2. Run the diagnostic probe from PowerShell or Command Prompt:
   ```powershell
   rusty-engine-probe.exe --dump
   ```
3. Open a GitHub Issue in [mmadej20/RustyEngine](https://github.com/mmadej20/RustyEngine/issues) and paste the anonymized `--dump` output along with your exact device model name.
