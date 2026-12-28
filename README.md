<p align="center">
  <img src="assets/omenway.png" width="96" height="96" alt="Omenway"/>
</p>

# Omenway

A lightweight, **zero-driver**, native Windows 11 control utility for **HP OMEN** and **HP Victus** laptops — built in **Rust** + **Windows 11 Fluent WebView2 (`wry`)** as a fast, low-memory replacement for HP OMEN Gaming Hub.

> **LEGAL DISCLAIMER (UNOFFICIAL SOFTWARE — AS-IS)**
> Omenway is an **unofficial, independent open-source project** and is **not affiliated with, endorsed by, or supported by HP Inc.**
> All hardware, WMI BIOS, fan, power, and keyboard lighting commands are provided **"AS-IS"** without warranty of any kind. Hardware-level settings (such as custom fan curves, thermal failsafe thresholds, and BIOS commands) are used **entirely at your own risk**. The authors and contributors accept no liability for hardware damage, overheating, data loss, or warranty issues.

---

## Why Omenway?

- **Zero Third-Party Kernel Drivers:** Strictly **NO PawnIO, NO WinRing0, NO custom `.sys` drivers**. All hardware control uses official Windows APIs (`COM/WMI` `hpqBIntM`, `PowrProf`, `ChangeDisplaySettingsEx`, `WM_POWERBROADCAST`, `SetWinEventHook`, Windows Battery IOCTL, `cfgmgr32.dll`, Task Scheduler, `hidapi`, `WinHTTP`) and official NVIDIA `nvml.dll`.
- **Single `.exe` Architecture:** No separate Windows background service/daemon. Runs from the system tray with event-driven listeners and **drops UI surfaces completely from memory when closed**.
- **dGPU-Friendly (Zero Hybrid Wakeups):** Launches WebView2 on-demand with `--disable-gpu` (destroying it completely on close for 0 MB idle UI RAM) and queries `cfgmgr32.dll` (`DEVPKEY_Device_PowerData`) before touching NVML — never wakes a sleeping `D3cold` discrete GPU.

---

## Core Features

- **Power & Performance Profiles:** Silent / Balanced / Performance / Custom synced with HP WMI `ThermalPolicy`, Windows Power Plans (`PowrProf`), and hidden CPU Turbo Boost (`PERFBOOSTMODE`: Off / Efficient / Aggressive).
- **Smart Fan Engine:**
  - Editable fan curves for **every profile** (plus independent Custom profile) with live operating dot and safe **Apply** commit.
  - Wide asymmetric hysteresis (`+5°C` up / `-7°C` down) + response delay (`3s`) to prevent fan sawtoothing.
  - `Max(CPU, GPU)` trigger, automatic BIOS level scaling displayed as **`% (RPM)`**, **Max Fan** / **Min Fan** quick switches, 45s BIOS watchdog refresh, and automatic **`95°C` Thermal Failsafe**.
  - Guaranteed **Auto Fan** handback on exit (`Drop`), `std::panic::set_hook`, `Ctrl+C`, Windows shutdown (`WM_QUERYENDSESSION`), and installer upgrade/uninstall.
- **GPU & Display:** MUX Switch (`hpqBIntM` + `HP_BIOSSetting` fallback, auto-hidden when unsupported), one-click 60 Hz / Max Hz built-in panel toggle (Windows CCD API), and Hybrid-mode dGPU wake `.exe` process list.
- **Keyboard RGB:** OmenCore-compatible WMI (`0x20009` + `0x2B` topology, including verified `8BD4` 1-zone offset-1 layout and 4-zone layouts) + allowlisted USB HID per-key keyboards (`hidapi`).
- **Event-Driven Automations:** AC/DC automatic switch (Silent + 60 Hz + keyboard dim on battery, restore on AC), sleep/resume BIOS recovery, `SetWinEventHook` fullscreen game detection + manual `.exe` profile rules, dual-path OMEN hardware key interception (`hpqBEvnt` + `WH_KEYBOARD_LL`), global hotkeys (`Ctrl+Alt+F9/F10/F11`), and non-focus-stealing click-through OSD.
- **Reliability & Distribution:** Automatic read-only capability probing, reversible HP conflicting service silencer (`HPOmenCap`, `HPAppHelperCap`, etc.), single-instance mutex + Named Pipe CLI bridge, privacy-safe diagnostic dump, atomic config storage (Portable via `portable.flag` or `%AppData%\Omenway`), Task Scheduler UAC-free Admin startup, and silent GitHub Releases updater.
- **Dual UI, Themes & 8 Languages:** Single-click compact tray popup + double-click full desktop window, Dark / Light / System themes, and built-in `EN`, `TR`, `DE`, `FR`, `ES`, `RU`, `ZH`, `PT` localization.

## Explicitly Out of Scope

- Fixed 80% battery charge limit (not exposed consistently on consumer HP WMI BIOS).
- HWiNFO-style 10-minute historical telemetry graphs.
- Screen/audio-reactive Ambilight RGB (wakes dGPU and consumes CPU).
- CPU TDP/Watt clamping or undervolting requiring kernel drivers.

---

## Verified Primary Test Hardware

| Field | Verified Value |
|---|---|
| Model | `Victus by HP Gaming Laptop 16-s0xxx` |
| Motherboard ID | `8BD4` |
| BIOS Version | `F.32` |
| CPU / GPU | AMD Ryzen 7 7840HS / NVIDIA GeForce RTX 4060 Laptop GPU |
| OS | Windows 11 (x64) |

---

## Installation & Usage

### Installed Mode (Recommended)
Run `Omenway-Setup-<version>.exe` (Inno Setup). Config is stored atomically in `%AppData%\Omenway\config.json`, and Task Scheduler can be enabled for UAC-free elevated startup (Administrator permission is required for HP BIOS WMI control).

### Portable Mode
Extract `Omenway-v<version>-Portable.zip` anywhere. Because `portable.flag` sits beside `omenway.exe`, all config and backups stay inside that folder.

### CLI Commands (Named Pipe Bridge)
```powershell
omenway.exe --diag [--out report.txt]   # Privacy-safe read-only hardware diagnostic dump
omenway.exe --profile silent            # silent | balanced | performance | custom
omenway.exe --turbo efficient           # off | efficient | aggressive
omenway.exe --auto-fan                  # Hand fan control safely back to BIOS Auto
omenway.exe --status                    # Query live hardware & power status
omenway.exe --quit                      # Gracefully stop running instance (restores Auto Fan)
```

---

## Building from Source

Requires Rust (MSVC toolchain on Windows 10/11 x64):

```powershell
cargo test --lib
cargo test --test integration_smoke
cargo build --release
.\scripts\package_release.ps1 -SkipBuild
```

---

## Credits & License

Licensed under the [MIT License](LICENSE).

HP WMI BIOS command tables, board quirk knowledge (`8BD4` single-zone layout, V1 fan handback safety, `cfgmgr32` D3 probe, unfiltered `hpqBEvnt`), and USB HID protocol research were cross-referenced with gratitude from:
- [OmenCore](https://github.com/theantipopau/omencore) (MIT)
- OmenMon
- Linux kernel `hp-wmi.c`
