# Third-Party Notices & Protocol References

RustyEngine is distributed under the **MIT License** (see `LICENSE.txt`).

## Clean-Room Protocol Documentation & Open-Source References

Hardware USB HID / Bluetooth battery and DPI protocol implementations in
`rusty-engine-peripherals` and PawnIO module integration in `rusty-engine-telemetry`
rely on publicly documented hardware specifications and community research from:

- **BatteryTray** (`https://github.com/qu1ncky/BatteryTray`) — MIT License.
  Used as an MIT-compatible reference for wireless peripheral HID, Bluetooth LE,
  keyboard, and controller protocol framing.
- **PawnIO & PawnIO.Modules** (`https://pawnio.eu/`, `https://github.com/namazso/PawnIO.Modules`) —
  Official signed PawnIO Windows driver (GPL-2.0-or-later, redistributed unmodified as
  an optional separate installer `PawnIO_setup.exe`) and LGPL-2.1-or-later module specs
  for safe AMD/Intel MSR, SMN, SMU, and SuperIO telemetry without WinRing0.
- **SteelSeries GameSense SDK** — publicly documented local HTTP JSON protocol
  for OLED bitmap/text rendering via SteelSeries GG.
- **Publicly documented USB HID & Bluetooth SIG specifications**:
  - Bluetooth SIG Battery Service (BAS `0x180F` / `0x2A19`),
  - USB HID Usage Tables (Battery System `0x85`, Generic Device Controls `0x06`),
  - Community-documented read-only HID battery/DPI packets for SteelSeries Arctis/Nova,
    Incott PixArt (`0x093A:522C`/`622C`), Logitech HID++ 2.0, Razer, Corsair Bragi,
    HyperX, ASUS ROG, CompX, Rongyuan, Xenta, SONiX, Sony DualSense/DS4, and Nintendo Switch.

All trademarks belong to their respective owners and are used strictly for device
identification and interoperability.
