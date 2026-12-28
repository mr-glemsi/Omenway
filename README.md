<div align="center">

<img src="assets/omenway.png" alt="Omenway" width="84" height="84" />

# Omenway

**Your HP laptop. Quiet, fast, under your control.**

A lightweight control utility for HP OMEN and Victus laptops on Windows 11. No account, no ads, no third-party kernel drivers.

[**Download for Windows x64**](https://github.com/mr-glemsi/Omenway/releases/latest) · [Release notes](https://github.com/mr-glemsi/Omenway/releases/latest)

</div>

<p align="center">
  <img src="assets/screenshots/overview.jpg" alt="Omenway Overview dashboard with live temperatures, fan speeds, quick controls, and apps waking the discrete GPU" width="820" />
</p>

<details>
<summary>More screenshots</summary>

<br />

<p align="center">
  <strong>Fan & Power</strong><br />
  <img src="assets/screenshots/fan-power.jpg" alt="Fan and Power tab with power modes, quick fan switches, and interactive fan curve editor" width="820" />
</p>

<p align="center">
  <strong>GPU & Display</strong><br />
  <img src="assets/screenshots/gpu-display.jpg" alt="GPU and Display tab with graphics mode switch, refresh rate toggle, and apps waking the discrete GPU" width="820" />
</p>

<p align="center">
  <strong>Keyboard RGB</strong><br />
  <img src="assets/screenshots/keyboard-rgb.jpg" alt="Keyboard RGB tab with color palette, lighting effects, and brightness presets" width="820" />
</p>

</details>

## Get started

1. **Download Omenway** from [Releases](https://github.com/mr-glemsi/Omenway/releases/latest) on Windows 11 x64 and extract the portable archive anywhere.
2. **Run as Administrator** so Omenway can communicate with your laptop's built-in hardware controls. You can also enable automatic startup in **Settings**.
3. **Click the tray icon** for instant profile, fan, and refresh rate switches, or **double-click** to open the full dashboard.

> [!WARNING]
> **Unofficial Software — Use at Your Own Risk**
>
> Omenway is an **unofficial, independent open-source project** and is **not affiliated with, endorsed by, or supported by HP Inc.**
>
> All hardware, fan, thermal, power, graphics, and keyboard lighting controls are provided **"AS-IS"** without warranty of any kind, express or implied. Changing hardware-level settings — including custom fan curves, thermal limits, power profiles, and graphics modes — is done **entirely at your own risk**.
>
> The authors and contributors accept **no responsibility or liability** for hardware damage, overheating, system instability, data loss, or warranty issues.

## What you can control

### Performance and cooling

| Feature | What you can do |
| --- | --- |
| **Power profiles** | Switch between Silent, Balanced, Performance, and Custom modes with coordinated Windows power plans and processor boost control. |
| **Custom fan curves** | Edit temperature-to-fan curves for every profile with smooth hysteresis so fans do not constantly ramp up and down. |
| **Quick fan modes** | Jump straight to Max Fan, Min Fan, Manual, or Auto from the tray popup or dashboard. |
| **Built-in thermal safety** | Automatic high-temperature failsafe protection and guaranteed return to automatic fan control when you exit or shut down Windows. |

### Display, graphics, and keyboard

| Feature | What you can do |
| --- | --- |
| **Graphics mode switch** | Switch between Hybrid and Discrete graphics on laptops that include a hardware display switch. |
| **Refresh rate toggle** | Toggle your built-in display between 60 Hz for battery life and maximum refresh rate for gaming in one click. |
| **Discrete GPU wake list** | See which running apps are keeping your discrete graphics card awake and close them directly from Omenway. |
| **Keyboard lighting** | Adjust colors, effects, and brightness on single-zone, four-zone, and compatible per-key keyboards. |

### Automations and daily use

- **Battery and AC switching** — Automatically shift to Silent mode, 60 Hz, and dimmed keyboard lighting on battery, then restore your plugged-in settings on AC power.
- **Game profiles** — Switch profiles automatically when fullscreen games or selected apps start, and revert when you exit.
- **Shortcuts and OMEN key** — Use your laptop's dedicated key or global shortcuts to cycle profiles, toggle Max Fan, or switch refresh rate with a clean on-screen indicator.
- **Tray popup, themes, and 8 languages** — Fast tray popup for quick changes, Dark / Light / System themes, and full localization in English, Türkçe, Deutsch, Français, Español, Русский, 简体中文, and Português.

## Supported hardware

Omenway detects your laptop's capabilities automatically at startup and includes more than 150 built-in HP motherboard profiles. Unlisted boards start with conservative defaults.

| Hardware | Support |
| --- | --- |
| **OMEN 15 / 16 / 17 laptops** | Primary target: power profiles, fan curves, monitoring, keyboard lighting, and graphics switching by model. |
| **Victus 15 / 16 laptops** | Power profiles, fan curves, monitoring, and keyboard lighting where supported by the model. |
| **OMEN MAX 16 / 17, OMEN Slim, OMEN Transcend** | Supported through live hardware detection and board profiles; lighting and graphics options depend on firmware support. |
| **OMEN desktops** | Monitoring and performance modes; fan writes are automatically disabled for safety. |
| **Other HP and non-HP machines** | Monitoring only; hardware control features are not targeted. |

If your laptop is unlisted, run `omenway.exe --diag --out report.txt` to export a privacy-safe diagnostic report without personal paths or serial numbers.

## Build from source

Requires the Rust MSVC toolchain on Windows 11 x64.

```powershell
cargo test --lib
cargo test --test integration_smoke
cargo build --release
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\package_release.ps1 -SkipBuild
```

## License

Omenway is free and open source under the [MIT License](LICENSE). Hardware protocol research and board compatibility tables were cross-referenced with [OmenCore](https://github.com/theantipopau/omencore) and open-source HP firmware documentation.
