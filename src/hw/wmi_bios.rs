#![allow(dead_code)]

use crate::hw::board_db::{self, BoardMatchKind, BoardProfile, ThermalProfileStyle};
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;
use thiserror::Error;

/// Shared secret required in `hpqBDataIn.Sign` ("SECU").
pub const BIOS_SIGN: [u8; 4] = [0x53, 0x45, 0x43, 0x55];

/// HP WMI BIOS command classes (`hpqBDataIn.Command`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BiosCmd {
    Default = 0x20008,
    Keyboard = 0x20009,
    Legacy = 0x00001,
    GpuMode = 0x00002,
}

/// Verified HP WMI BIOS command types (`hpqBDataIn.CommandType`).
pub mod opcode {
    // Default (0x20008)
    pub const FAN_GET_COUNT: u32 = 0x10;
    pub const VICTUS_FAN_TACHOMETER: u32 = 0x11;
    pub const FAN_MODE_SET: u32 = 0x1A;
    pub const GPU_GET_POWER: u32 = 0x21;
    pub const GPU_SET_POWER: u32 = 0x22;
    pub const TEMP_GET: u32 = 0x23;
    pub const FAN_MAX_GET: u32 = 0x26;
    pub const FAN_MAX_SET: u32 = 0x27;
    pub const SYSTEM_GET_DATA: u32 = 0x28;
    pub const KBD_PLATFORM_INFO: u32 = 0x2B;
    pub const FAN_GET_LEVEL: u32 = 0x2D;
    pub const FAN_SET_LEVEL: u32 = 0x2E;
    pub const FAN_GET_TABLE: u32 = 0x2F;
    pub const IDLE_SET: u32 = 0x31;
    pub const FAN_GET_LEVEL_V2: u32 = 0x37;
    pub const FAN_GET_RPM_V2: u32 = 0x38;

    // Keyboard (0x20009)
    pub const KBD_TYPE_GET: u32 = 0x01;
    pub const KBD_COLOR_GET: u32 = 0x02;
    pub const KBD_COLOR_SET: u32 = 0x03;
    pub const KBD_BRIGHTNESS_GET: u32 = 0x04;
    pub const KBD_BACKLIGHT_SET: u32 = 0x05;
    pub const KBD_ANIMATION_GET: u32 = 0x06;
    pub const KBD_ANIMATION_SET: u32 = 0x07;

    // Legacy (0x00001) / GpuMode (0x00002)
    pub const ADAPTER_GET: u32 = 0x0F;
    pub const GPU_MODE: u32 = 0x52;
}

#[derive(Debug, Error)]
pub enum WmiError {
    #[error("WMI BIOS interface unavailable: {0}")]
    Unavailable(String),
    #[error("COM/WMI error: {0}")]
    Com(String),
    #[error("BIOS rejected command {cmd:#x}/{op:#04x} with rwReturnCode={code}")]
    BiosReturnCode { cmd: u32, op: u32, code: i32 },
    #[error("Fan write blocked by desktop chassis safety guard")]
    DesktopBlocked,
    #[error("Operation unsupported on this hardware: {0}")]
    Unsupported(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThermalPolicyVersion {
    V0,
    V1,
    V2,
    Unknown(u8),
}

impl From<u8> for ThermalPolicyVersion {
    fn from(v: u8) -> Self {
        match v {
            0 => Self::V0,
            1 => Self::V1,
            2 => Self::V2,
            other => Self::Unknown(other),
        }
    }
}

impl ThermalPolicyVersion {
    pub fn is_v2_or_newer(self) -> bool {
        matches!(self, Self::V2) || matches!(self, Self::Unknown(v) if v >= 2)
    }

    pub fn is_v1_or_newer(self) -> bool {
        !matches!(self, Self::V0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FanMode {
    Default,
    Performance,
    Cool,
}

impl FanMode {
    pub fn wire_byte(self, policy: ThermalPolicyVersion) -> u8 {
        if policy.is_v1_or_newer() {
            match self {
                Self::Default => 0x30,
                Self::Performance => 0x31,
                Self::Cool => 0x50,
            }
        } else {
            match self {
                Self::Default => 0x00,
                Self::Performance => 0x01,
                Self::Cool => 0x02,
            }
        }
    }

    /// Resolves wire byte taking Victus-S boards (e.g. `8BD4` Victus 16-s0xxx) into account.
    /// Per Linux mainline `hp-wmi.c` (`victus_s_thermal_params`), Victus-S uses `0x00` for
    /// Default/Balanced/Low-Power and `0x01` for Performance (differentiating Quiet vs Balanced
    /// via `GPU_SET_POWER` `0x22` cTGP/PPAB).
    pub fn wire_byte_for_board(self, policy: ThermalPolicyVersion, victus_s_thermal: bool) -> u8 {
        if victus_s_thermal {
            self.wire_byte_for_style(policy, ThermalProfileStyle::VictusS)
        } else {
            self.wire_byte(policy)
        }
    }

    /// Resolves wire byte using the board's verified [`ThermalProfileStyle`] convention.
    pub fn wire_byte_for_style(
        self,
        policy: ThermalPolicyVersion,
        style: ThermalProfileStyle,
    ) -> u8 {
        match style {
            ThermalProfileStyle::Standard => self.wire_byte(policy),
            ThermalProfileStyle::ForceV0 => self.wire_byte(ThermalPolicyVersion::V0),
            ThermalProfileStyle::Victus => match self {
                Self::Default => 0x00,
                Self::Performance => 0x01,
                Self::Cool => 0x03,
            },
            ThermalProfileStyle::VictusS => match self {
                Self::Performance => 0x01,
                Self::Default | Self::Cool => 0x00,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuMode {
    Hybrid = 0x00,
    Discrete = 0x01,
    Optimus = 0x02,
}

impl GpuMode {
    pub fn decode(byte: u8) -> Option<Self> {
        match byte {
            0x00 => Some(Self::Hybrid),
            0x01 => Some(Self::Discrete),
            0x02 => Some(Self::Optimus),
            _ => None,
        }
    }

    pub fn bios_setting_value(self) -> &'static str {
        match self {
            Self::Discrete => "Discrete",
            Self::Hybrid | Self::Optimus => "Hybrid",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardLightingType {
    None,
    Normal,
    FourZoneWithNumpad,
    FourZoneWithoutNumpad,
    RgbPerKey,
    OneZoneWithNumpad,
    OneZoneWithoutNumpad,
}

impl KeyboardLightingType {
    pub fn decode(raw: u8) -> Option<Self> {
        match raw as i8 {
            -1 => Some(Self::None),
            0 => Some(Self::Normal),
            1 => Some(Self::FourZoneWithNumpad),
            2 => Some(Self::FourZoneWithoutNumpad),
            3 => Some(Self::RgbPerKey),
            4 => Some(Self::OneZoneWithNumpad),
            5 => Some(Self::OneZoneWithoutNumpad),
            _ => None,
        }
    }

    pub fn is_one_zone(self) -> bool {
        matches!(self, Self::OneZoneWithNumpad | Self::OneZoneWithoutNumpad)
    }

    pub fn is_four_zone(self) -> bool {
        matches!(self, Self::FourZoneWithNumpad | Self::FourZoneWithoutNumpad)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmartAdapterStatus {
    Error,
    NotSupported,
    MeetsRequirement,
    BelowRequirement,
    BatteryPower,
    NotFunctioning,
    ConnectedTypeC,
    Unknown(i8),
}

impl SmartAdapterStatus {
    pub fn decode(raw: u8) -> Self {
        match raw as i8 {
            -1 => Self::Error,
            0 => Self::NotSupported,
            1 => Self::MeetsRequirement,
            2 => Self::BelowRequirement,
            3 => Self::BatteryPower,
            4 => Self::NotFunctioning,
            5 => Self::ConnectedTypeC,
            v => Self::Unknown(v),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterInfo {
    pub status: SmartAdapterStatus,
    pub supports_barrel: bool,
    pub usbc_design_watts: u16,
    pub connected_watts: Option<u16>,
    pub raw: Vec<u8>,
}

impl AdapterInfo {
    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < 4 {
            return None;
        }
        let connected_watts = if data[3] == 0xFF {
            None
        } else {
            Some(u16::from(data[3]) * 5)
        };
        Some(Self {
            status: SmartAdapterStatus::decode(data[0]),
            supports_barrel: (data[1] & 0x80) != 0,
            usbc_design_watts: u16::from(data[2]) * 5,
            connected_watts,
            raw: data[..4].to_vec(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemDesignData {
    pub shipping_adapter_watts: u16,
    pub thermal_policy: ThermalPolicyVersion,
    pub sw_fan_control: bool,
    pub extreme_mode_support: bool,
    pub dt_bios_control: bool,
    pub two_byte_pl4: bool,
    pub bios_oc_support: bool,
    pub gpu_mode_switch_bits: u8,
    pub default_cpu_power_limit_with_gpu_watts: u8,
    pub pch_overheat_support: bool,
    pub vr_sensor_support: bool,
    pub hotkey_fn_p: bool,
    pub hotkey_fn_f1: bool,
    pub raw_12: [u8; 12],
}

impl SystemDesignData {
    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < 12 {
            return None;
        }
        let mut raw_12 = [0u8; 12];
        raw_12.copy_from_slice(&data[..12]);
        Some(Self {
            shipping_adapter_watts: u16::from_le_bytes([data[0], data[1]]),
            thermal_policy: ThermalPolicyVersion::from(data[3]),
            sw_fan_control: (data[4] & 0x01) != 0,
            extreme_mode_support: (data[4] & 0x02) != 0,
            dt_bios_control: (data[4] & 0x08) != 0,
            two_byte_pl4: (data[4] & 0x10) != 0,
            bios_oc_support: (data[6] & 0x01) != 0,
            gpu_mode_switch_bits: data[7],
            default_cpu_power_limit_with_gpu_watts: data[8],
            pch_overheat_support: (data[10] & 0x04) != 0,
            vr_sensor_support: (data[10] & 0x08) != 0,
            hotkey_fn_p: (data[11] & 0x01) != 0,
            hotkey_fn_f1: (data[11] & 0x02) != 0,
            raw_12,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FanTableEntry {
    pub cpu_rpm_100: u8,
    pub gpu_rpm_100: u8,
    pub noise_db: u8,
}

pub fn decode_fan_table(data: &[u8]) -> Option<Vec<FanTableEntry>> {
    if data.len() < 5 || data[0] == 0 {
        return None;
    }
    let mut rows = Vec::new();
    let mut i = 2;
    while i + 2 < data.len() {
        let (c, g, n) = (data[i], data[i + 1], data[i + 2]);
        if c == 0 && g == 0 && n == 0 {
            break;
        }
        rows.push(FanTableEntry {
            cpu_rpm_100: c,
            gpu_rpm_100: g,
            noise_db: n,
        });
        i += 3;
    }
    if rows.is_empty() {
        None
    } else {
        Some(rows)
    }
}

pub fn parse_fan_rpm_buffer(buf: &[u8]) -> Option<(u16, u16)> {
    if buf.len() < 4 {
        return None;
    }
    let f1_le = u16::from_le_bytes([buf[0], buf[1]]);
    let f2_le = u16::from_le_bytes([buf[2], buf[3]]);
    if f1_le <= 8000 && f2_le <= 8000 {
        return Some((f1_le, f2_le));
    }
    let f1_be = u16::from_be_bytes([buf[0], buf[1]]);
    let f2_be = u16::from_be_bytes([buf[2], buf[3]]);
    if f1_be <= 8000 && f2_be <= 8000 {
        return Some((f1_be, f2_be));
    }
    None
}

/// Board-specific hardware safety quirks verified from community field evidence
/// (OmenCore `ModelCapabilityDatabase` / `KeyboardModelDatabase` + Linux `hp-wmi.c`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoardQuirks {
    /// Whether `SetFanLevel(0, 0)` after `SetFanMode(Default)` is safe on V1 firmware.
    /// `false` on `8BD4` (Victus 16-s0xxx): `SetFanLevel(0, 0)` can stall fans at 0 RPM.
    pub allow_v1_floor_clear: bool,
    /// Single-zone keyboards expecting `[count=1, R, G, B]` at offset 1 (no 24-byte pad).
    /// Confirmed on `8BD4` (Victus 16-s0xxx) and `8C9C` (Victus 16 2023/2024 AMD).
    pub one_zone_color_after_count: bool,
    /// Four-zone keyboards expecting 12 RGB bytes at offset 1 (no 24-byte pad).
    /// Confirmed on `8BCD`.
    pub four_zone_color_after_count: bool,
    /// Firmware exposing `0x11` Victus tachometer endpoint (`8C2F` BIOS `F.08`).
    pub victus_tachometer: bool,
    /// HP Victus-S thermal profile boards (`hp-wmi.c` `victus_s_board_params`):
    /// `0x1A` uses `0x00` (Default/Eco) and `0x01` (Performance) + `0x22` GPU cTGP/PPAB.
    pub victus_s_thermal: bool,
    /// Resolved HP WMI `0x1A` thermal wire-byte convention for this board.
    pub thermal_style: ThermalProfileStyle,
    /// Optional verified per-board maximum WMI fan level ceiling (e.g. `63` on `8BCD`,
    /// `60` on `8D87`/`8A43`, `45` on `8E10`, `100` on `8BAB`/`8D41`/`8D42`).
    pub max_fan_level: Option<u8>,
    /// Default physical fan count used when firmware `FanCount (0x10)` does not reply.
    pub default_fan_count: u8,
    /// True on HP OMEN Desktop chassis where firmware fan writes must be blocked for safety.
    pub fan_writes_blocked: bool,
}

impl Default for BoardQuirks {
    fn default() -> Self {
        Self {
            allow_v1_floor_clear: false,
            one_zone_color_after_count: false,
            four_zone_color_after_count: false,
            victus_tachometer: false,
            victus_s_thermal: false,
            thermal_style: ThermalProfileStyle::Standard,
            max_fan_level: None,
            default_fan_count: 2,
            fan_writes_blocked: false,
        }
    }
}

impl BoardQuirks {
    pub fn for_board(board_id: &str, bios_version: &str) -> Self {
        Self::for_hardware(board_id, "", bios_version)
    }

    /// Resolves board safety quirks from `(board_id, model_name, bios_version)`.
    ///
    /// Exact and disambiguated board-ID matches apply all verified per-board quirks.
    /// Model-name-pattern-only matches stay conservative (fan count + desktop guard only)
    /// so unconfirmed boards never inherit risky per-board write overrides.
    pub fn for_hardware(board_id: &str, model_name: &str, bios_version: &str) -> Self {
        let board = board_id.trim().to_ascii_uppercase();
        let bios = bios_version.trim().to_ascii_uppercase();
        let mut quirks = Self::default();

        if let Some((profile, match_kind)) = board_db::lookup_board(board_id, model_name) {
            quirks.default_fan_count = profile.default_fan_count;
            quirks.fan_writes_blocked = profile.fan_writes_blocked;

            if matches!(
                match_kind,
                BoardMatchKind::ExactBoardId | BoardMatchKind::DisambiguatedBoardId
            ) {
                quirks.allow_v1_floor_clear = profile.allow_v1_floor_clear;
                quirks.one_zone_color_after_count = profile.one_zone_color_after_count;
                quirks.four_zone_color_after_count = profile.four_zone_color_after_count;
                quirks.thermal_style = profile.thermal_style;
                quirks.victus_s_thermal = profile.thermal_style == ThermalProfileStyle::VictusS;
                quirks.max_fan_level = profile.max_fan_level;
            }
        }

        if board == "8C2F" && bios == "F.08" {
            quirks.victus_tachometer = true;
        }
        if board_db::is_desktop_model_name(model_name) {
            quirks.fan_writes_blocked = true;
        }

        quirks
    }
}

/// Builds a 128-byte HP WMI ColorTable payload respecting board-specific offset rules.
pub fn build_color_table(
    zone_colors: &[[u8; 3]],
    zone_count: u8,
    quirks: BoardQuirks,
) -> [u8; 128] {
    let mut table = [0u8; 128];
    table[0] = zone_count;

    if zone_count == 1 && quirks.one_zone_color_after_count {
        if let Some(rgb) = zone_colors.first() {
            table[1..4].copy_from_slice(rgb);
        }
        return table;
    }

    let offset = if zone_count > 1 && quirks.four_zone_color_after_count {
        1
    } else {
        25 // 1 byte count + 24 bytes pad
    };

    for (idx, rgb) in zone_colors.iter().take(4).enumerate() {
        let pos = offset + idx * 3;
        table[pos..pos + 3].copy_from_slice(rgb);
    }
    table
}

#[derive(Debug, Clone, Default)]
pub struct HardwareIdentity {
    pub manufacturer: String,
    pub model: String,
    pub board_id: String,
    pub bios_version: String,
    pub is_desktop: bool,
}

#[derive(Debug, Clone)]
pub struct ProbeRecord {
    pub label: String,
    pub cmd: u32,
    pub opcode: u32,
    pub out_size: u16,
    pub return_code: Option<i32>,
    pub raw_hex: String,
    pub note: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuxBackend {
    None,
    WmiBios52,
    HpBiosSetting,
}

#[derive(Debug, Clone)]
pub struct HardwareCapabilities {
    pub wmi_available: bool,
    pub fan_count: u8,
    pub fan_count_from_firmware: bool,
    pub thermal_policy: ThermalPolicyVersion,
    pub max_fan_level: u8,
    pub supports_fan_level: bool,
    pub supports_fan_table: bool,
    pub supports_max_fan: bool,
    pub supports_direct_rpm_v2: bool,
    pub supports_bios_temps: bool,
    pub mux_backend: MuxBackend,
    pub mux_setting_name: Option<String>,
    pub initial_mux_mode: Option<GpuMode>,
    pub keyboard_lighting: Option<KeyboardLightingType>,
    pub supports_kbd_brightness: bool,
    pub supports_kbd_color_table: bool,
    pub system_design: Option<SystemDesignData>,
    pub adapter_info: Option<AdapterInfo>,
    pub quirks: BoardQuirks,
    pub board_profile: Option<&'static BoardProfile>,
    pub board_match: Option<BoardMatchKind>,
}

impl Default for HardwareCapabilities {
    fn default() -> Self {
        Self {
            wmi_available: false,
            fan_count: 2,
            fan_count_from_firmware: false,
            thermal_policy: ThermalPolicyVersion::V1,
            max_fan_level: 55,
            supports_fan_level: false,
            supports_fan_table: false,
            supports_max_fan: false,
            supports_direct_rpm_v2: false,
            supports_bios_temps: false,
            mux_backend: MuxBackend::None,
            mux_setting_name: None,
            initial_mux_mode: None,
            keyboard_lighting: None,
            supports_kbd_brightness: false,
            supports_kbd_color_table: false,
            system_design: None,
            adapter_info: None,
            quirks: BoardQuirks::default(),
            board_profile: None,
            board_match: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CommandLogEntry {
    pub cmd: u32,
    pub opcode: u32,
    pub success: bool,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct BiosCallOutput {
    pub return_code: i32,
    pub data: Vec<u8>,
}

/// Official Windows COM/WMI client for `root\wmi` -> `hpqBIntM` (`hpqBIOSInt*`).
pub struct HpWmiBios {
    identity: HardwareIdentity,
    capabilities: HardwareCapabilities,
    probes: Vec<ProbeRecord>,
    history: Mutex<VecDeque<CommandLogEntry>>,
    #[cfg(windows)]
    backend: Option<win_com::WmiConnection>,
}

impl HpWmiBios {
    /// Connects to `root\wmi` (`hpqBIntM`) and runs a read-only capability probe.
    pub fn open_and_probe() -> Self {
        let mut identity = read_hardware_identity();
        let matched = board_db::lookup_board(&identity.board_id, &identity.model);
        let quirks =
            BoardQuirks::for_hardware(&identity.board_id, &identity.model, &identity.bios_version);
        if quirks.fan_writes_blocked {
            identity.is_desktop = true;
        }
        let mut caps = HardwareCapabilities {
            fan_count: quirks.default_fan_count,
            quirks,
            board_profile: matched.map(|(p, _)| p),
            board_match: matched.map(|(_, k)| k),
            ..HardwareCapabilities::default()
        };
        let mut probes = Vec::new();

        #[cfg(windows)]
        let backend = match win_com::WmiConnection::connect() {
            Ok(conn) => {
                caps.wmi_available = true;
                Some(conn)
            }
            Err(err) => {
                probes.push(ProbeRecord {
                    label: "Connect(root\\wmi:hpqBIntM)".into(),
                    cmd: 0,
                    opcode: 0,
                    out_size: 0,
                    return_code: None,
                    raw_hex: String::new(),
                    note: format!("Failed: {err}"),
                });
                None
            }
        };

        let mut instance = Self {
            identity,
            capabilities: caps,
            probes,
            history: Mutex::new(VecDeque::with_capacity(50)),
            #[cfg(windows)]
            backend,
        };

        if instance.capabilities.wmi_available {
            instance.run_readonly_probe();
        }
        instance
    }

    pub fn identity(&self) -> &HardwareIdentity {
        &self.identity
    }

    pub fn capabilities(&self) -> &HardwareCapabilities {
        &self.capabilities
    }

    pub fn probes(&self) -> &[ProbeRecord] {
        &self.probes
    }

    pub fn is_available(&self) -> bool {
        self.capabilities.wmi_available
    }

    pub fn recent_history(&self) -> Vec<CommandLogEntry> {
        self.history
            .lock()
            .map(|h| h.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn record_history(&self, cmd: u32, op: u32, success: bool, detail: impl Into<String>) {
        if let Ok(mut h) = self.history.lock() {
            if h.len() >= 50 {
                h.pop_front();
            }
            h.push_back(CommandLogEntry {
                cmd,
                opcode: op,
                success,
                detail: detail.into(),
            });
        }
    }

    /// Low-level HP BIOS WMI call returning raw `rwReturnCode` + `Data`.
    pub fn send_raw(
        &self,
        cmd: BiosCmd,
        op: u32,
        in_data: Option<&[u8]>,
        out_size: u16,
    ) -> Result<BiosCallOutput, WmiError> {
        let is_fan_write = cmd == BiosCmd::Default
            && matches!(
                op,
                opcode::FAN_SET_LEVEL | opcode::FAN_MODE_SET | opcode::FAN_MAX_SET
            );
        if is_fan_write && self.identity.is_desktop {
            self.record_history(cmd as u32, op, false, "Blocked by desktop guard");
            return Err(WmiError::DesktopBlocked);
        }

        #[cfg(windows)]
        {
            let conn = self
                .backend
                .as_ref()
                .ok_or_else(|| WmiError::Unavailable("Not connected".into()))?;
            match conn.invoke(cmd as u32, op, in_data, out_size) {
                Ok(out) => {
                    let ok = out.return_code == 0;
                    self.record_history(
                        cmd as u32,
                        op,
                        ok,
                        format!("Ret={} len={}", out.return_code, out.data.len()),
                    );
                    Ok(out)
                }
                Err(err) => {
                    self.record_history(cmd as u32, op, false, err.to_string());
                    Err(err)
                }
            }
        }

        #[cfg(not(windows))]
        {
            let _ = (cmd, op, in_data, out_size);
            Err(WmiError::Unavailable("Windows only".into()))
        }
    }

    /// Convenience wrapper requiring `rwReturnCode == 0`.
    pub fn send_ok(
        &self,
        cmd: BiosCmd,
        op: u32,
        in_data: Option<&[u8]>,
        out_size: u16,
    ) -> Result<Vec<u8>, WmiError> {
        let out = self.send_raw(cmd, op, in_data, out_size)?;
        if out.return_code != 0 {
            return Err(WmiError::BiosReturnCode {
                cmd: cmd as u32,
                op,
                code: out.return_code,
            });
        }
        Ok(out.data)
    }

    fn run_readonly_probe(&mut self) {
        // 1. SystemDesignData (0x20008 / 0x28, out 128)
        let mut sys_ok = self.probe_system_design();
        if !sys_ok {
            // 2023+ models sometimes require a lightweight heartbeat before answering 0x28.
            for _ in 0..3 {
                let _ = self.send_raw(BiosCmd::Default, opcode::FAN_GET_COUNT, Some(&[0; 4]), 4);
                thread::sleep(Duration::from_millis(150));
                if self.probe_system_design() {
                    sys_ok = true;
                    break;
                }
            }
        }

        // 2. FanCount (0x20008 / 0x10)
        if !self.capabilities.quirks.victus_tachometer {
            self.record_probe("FanCount", BiosCmd::Default, opcode::FAN_GET_COUNT, Some(&[0; 4]), 4, |out, caps| {
                if out.return_code == 0 && !out.data.is_empty() && out.data[0] > 0 {
                    caps.fan_count = out.data[0];
                    caps.fan_count_from_firmware = true;
                    format!("{} fans", out.data[0])
                } else {
                    "unavailable".into()
                }
            });
        }

        // 3. FanLevel (0x20008 / 0x2D, out 128)
        self.record_probe("FanLevel", BiosCmd::Default, opcode::FAN_GET_LEVEL, Some(&[0; 4]), 128, |out, caps| {
            if out.return_code == 0 && out.data.len() >= 2 {
                caps.supports_fan_level = true;
                format!(
                    "f1={} (~{} RPM), f2={} (~{} RPM)",
                    out.data[0],
                    u16::from(out.data[0]) * 100,
                    out.data[1],
                    u16::from(out.data[1]) * 100
                )
            } else {
                "unsupported".into()
            }
        });

        // 4. FanTable (0x20008 / 0x2F, out 128)
        self.record_probe("FanTable", BiosCmd::Default, opcode::FAN_GET_TABLE, Some(&[0; 4]), 128, |out, caps| {
            if out.return_code == 0 {
                if let Some(rows) = decode_fan_table(&out.data) {
                    caps.supports_fan_table = true;
                    if caps.quirks.victus_tachometer && !out.data.is_empty() {
                        caps.fan_count = out.data[0];
                        caps.fan_count_from_firmware = true;
                    }
                    return format!("{} rows", rows.len());
                }
            }
            "not supported (use FanLevel + watchdog)".into()
        });

        // 5. Direct V2 RPM (0x20008 / 0x38, out 128)
        self.record_probe("FanRpmV2", BiosCmd::Default, opcode::FAN_GET_RPM_V2, Some(&[0; 4]), 128, |out, caps| {
            if out.return_code == 0 {
                if let Some((f1, f2)) = parse_fan_rpm_buffer(&out.data) {
                    caps.supports_direct_rpm_v2 = true;
                    return format!("CPU={} RPM, GPU={} RPM", f1, f2);
                }
            }
            "not supported (V1 level*100)".into()
        });

        // 6. MaxFan (0x20008 / 0x26, out 4)
        self.record_probe("MaxFan", BiosCmd::Default, opcode::FAN_MAX_GET, Some(&[0; 4]), 4, |out, caps| {
            if out.return_code == 0 && !out.data.is_empty() {
                caps.supports_max_fan = true;
                format!("active={}", out.data[0] != 0)
            } else {
                "unsupported".into()
            }
        });

        // 7. BIOS Temperature Sensors (0x20008 / 0x23, indices 0..=3)
        for idx in 0u8..=3u8 {
            let label = format!("Temp[{idx}]");
            let payload = [idx, 0, 0, 0];
            self.record_probe(&label, BiosCmd::Default, opcode::TEMP_GET, Some(&payload), 4, |out, caps| {
                if out.return_code == 0 && !out.data.is_empty() {
                    let v = out.data[0];
                    if (1..110).contains(&v) {
                        caps.supports_bios_temps = true;
                    }
                    format!("{v} °C (raw 0x{v:02X})")
                } else {
                    "n/a".into()
                }
            });
        }

        // 7b. ACPI Thermal Zone probe (MSAcpi_ThermalZoneTemperature on root\wmi)
        #[cfg(windows)]
        {
            let acpi_t = self.backend.as_ref().and_then(|b| b.query_acpi_max_temp_c());
            self.probes.push(ProbeRecord {
                label: "AcpiThermalZone".into(),
                cmd: 0,
                opcode: 0,
                out_size: 0,
                return_code: acpi_t.map(|_| 0),
                raw_hex: String::new(),
                note: acpi_t
                    .map(|t| format!("{t} °C (MSAcpi_ThermalZoneTemperature)"))
                    .unwrap_or_else(|| "n/a".into()),
            });

            let ct_t = win_com::read_core_temp_shm_c();
            self.probes.push(ProbeRecord {
                label: "CoreTempShm".into(),
                cmd: 0,
                opcode: 0,
                out_size: 0,
                return_code: ct_t.map(|_| 0),
                raw_hex: String::new(),
                note: ct_t
                    .map(|t| format!("{t} °C (CoreTempMappingObject)"))
                    .unwrap_or_else(|| "not running".into()),
            });
        }

        // 8. GPU Mode via Legacy 0x52
        let mut mux_via_52 = false;
        self.record_probe("GpuMode(Legacy 0x52)", BiosCmd::Legacy, opcode::GPU_MODE, None, 4, |out, caps| {
            if out.return_code == 0 && !out.data.is_empty() {
                if let Some(mode) = GpuMode::decode(out.data[0]) {
                    caps.mux_backend = MuxBackend::WmiBios52;
                    caps.initial_mux_mode = Some(mode);
                    mux_via_52 = true;
                    return format!("{mode:?}");
                }
            }
            "not supported via Legacy 0x52".into()
        });

        // 8b. MUX Fallback via HPBIOS_BIOSEnumeration / HP_BIOSSetting
        if !mux_via_52 {
            #[cfg(windows)]
            {
                if let Some((ns, setting_name, current)) = win_com::probe_hp_bios_mux_setting() {
                    self.capabilities.mux_backend = MuxBackend::HpBiosSetting;
                    self.capabilities.mux_setting_name = Some(setting_name.clone());
                    let cur_up = current.to_ascii_uppercase();
                    if cur_up.contains("DISCRETE") || cur_up.contains("DGPU") {
                        self.capabilities.initial_mux_mode = Some(GpuMode::Discrete);
                    } else if cur_up.contains("HYBRID") || cur_up.contains("OPTIMUS") {
                        self.capabilities.initial_mux_mode = Some(GpuMode::Hybrid);
                    }
                    self.probes.push(ProbeRecord {
                        label: format!("MuxFallback({ns})"),
                        cmd: 0,
                        opcode: 0,
                        out_size: 0,
                        return_code: Some(0),
                        raw_hex: String::new(),
                        note: format!("Found '{setting_name}' = '{current}'"),
                    });
                } else {
                    self.probes.push(ProbeRecord {
                        label: "MuxFallback(HP_BIOSSetting)".into(),
                        cmd: 0,
                        opcode: 0,
                        out_size: 0,
                        return_code: None,
                        raw_hex: String::new(),
                        note: "No GPU/Graphics BIOS setting found".into(),
                    });
                }
            }
        }

        // 9. Keyboard Topology (0x20008 / 0x2B): try empty input first, then [0; 4] (required on 8BD4)
        let mut topo_found = false;
        self.record_probe("KbdTopology(empty)", BiosCmd::Default, opcode::KBD_PLATFORM_INFO, None, 4, |out, caps| {
            if out.return_code == 0 && !out.data.is_empty() {
                if let Some(t) = KeyboardLightingType::decode(out.data[0]) {
                    caps.keyboard_lighting = Some(t);
                    topo_found = true;
                    return format!("{t:?}");
                }
            }
            "empty call refused/unknown".into()
        });
        if !topo_found {
            self.record_probe("KbdTopology(4B-zero)", BiosCmd::Default, opcode::KBD_PLATFORM_INFO, Some(&[0; 4]), 4, |out, caps| {
                if out.return_code == 0 && !out.data.is_empty() {
                    if let Some(t) = KeyboardLightingType::decode(out.data[0]) {
                        caps.keyboard_lighting = Some(t);
                        return format!("{t:?}");
                    }
                }
                "unknown".into()
            });
        }

        // 10. Keyboard Brightness (0x20009 / 0x04) & ColorTable (0x20009 / 0x02)
        self.record_probe("KbdBrightness", BiosCmd::Keyboard, opcode::KBD_BRIGHTNESS_GET, Some(&[0; 4]), 4, |out, caps| {
            if out.return_code == 0 && !out.data.is_empty() {
                caps.supports_kbd_brightness = true;
                format!("raw=0x{:02X}", out.data[0])
            } else {
                "unsupported".into()
            }
        });
        self.record_probe("KbdColorTable", BiosCmd::Keyboard, opcode::KBD_COLOR_GET, Some(&[0; 4]), 128, |out, caps| {
            if out.return_code == 0 && !out.data.is_empty() {
                caps.supports_kbd_color_table = true;
                format!("byte0=0x{:02X} ({} bytes)", out.data[0], out.data.len())
            } else {
                "unsupported".into()
            }
        });

        // 11. GPU Power / cTGP + PPAB (0x20008 / 0x21, out 4)
        self.record_probe("GpuPower", BiosCmd::Default, opcode::GPU_GET_POWER, Some(&[0; 4]), 4, |out, _caps| {
            if out.return_code == 0 && out.data.len() >= 4 {
                format!(
                    "ctgp={}, ppab={}, dstate={}, peakTemp={}°C",
                    out.data[0], out.data[1], out.data[2], out.data[3]
                )
            } else {
                "unsupported".into()
            }
        });

        // 12. Smart Adapter (Legacy 0x0F)
        self.record_probe("SmartAdapter", BiosCmd::Legacy, opcode::ADAPTER_GET, None, 4, |out, caps| {
            if out.return_code == 0 {
                if let Some(info) = AdapterInfo::decode(&out.data) {
                    let summary = format!(
                        "{:?}, connected={:?}W, usbc_design={}W",
                        info.status, info.connected_watts, info.usbc_design_watts
                    );
                    caps.adapter_info = Some(info);
                    return summary;
                }
            }
            "unsupported".into()
        });

        // Determine MaxFanLevel priority:
        // 1. Verified per-board MaxFanLevel from board database (e.g. 63 on 8BCD, 60 on 8D87/8A43,
        //    45 on 8E10, 100 on 8BAB/8D41/8D42, 55 on classic V1 boards).
        // 2. ThermalPolicy V2+ => 100%, V0/V1 => 55 krpm.
        self.capabilities.max_fan_level = self.capabilities.quirks.max_fan_level.unwrap_or_else(
            || {
                if self.capabilities.thermal_policy.is_v2_or_newer() {
                    100
                } else {
                    55
                }
            },
        );

        if !sys_ok && !self.capabilities.supports_fan_level && !self.capabilities.supports_max_fan {
            self.capabilities.wmi_available = false;
        }
    }

    fn probe_system_design(&mut self) -> bool {
        let mut ok = false;
        self.record_probe("SystemDesign", BiosCmd::Default, opcode::SYSTEM_GET_DATA, Some(&[0; 4]), 128, |out, caps| {
            if out.return_code == 0 {
                if let Some(design) = SystemDesignData::decode(&out.data) {
                    caps.thermal_policy = design.thermal_policy;
                    let note = format!(
                        "policy={:?}, sw_fan={}, ship_psu={}W, gpu_mux_bits=0x{:02X}",
                        design.thermal_policy,
                        design.sw_fan_control,
                        design.shipping_adapter_watts,
                        design.gpu_mode_switch_bits
                    );
                    caps.system_design = Some(design);
                    ok = true;
                    return note;
                }
            }
            "failed/short".into()
        });
        ok
    }

    fn record_probe<F>(
        &mut self,
        label: &str,
        cmd: BiosCmd,
        op: u32,
        in_data: Option<&[u8]>,
        out_size: u16,
        parse: F,
    ) where
        F: FnOnce(&BiosCallOutput, &mut HardwareCapabilities) -> String,
    {
        match self.send_raw(cmd, op, in_data, out_size) {
            Ok(out) => {
                let raw_hex = format_hex_preview(&out.data, 16);
                let note = parse(&out, &mut self.capabilities);
                self.probes.push(ProbeRecord {
                    label: label.into(),
                    cmd: cmd as u32,
                    opcode: op,
                    out_size,
                    return_code: Some(out.return_code),
                    raw_hex,
                    note,
                });
            }
            Err(err) => {
                self.probes.push(ProbeRecord {
                    label: label.into(),
                    cmd: cmd as u32,
                    opcode: op,
                    out_size,
                    return_code: None,
                    raw_hex: String::new(),
                    note: format!("Error: {err}"),
                });
            }
        }
    }

    // ── Runtime Hardware Control API ─────────────────────────────────────────

    pub fn get_fan_levels(&self) -> Result<(u8, u8), WmiError> {
        if self.capabilities.thermal_policy.is_v2_or_newer() {
            if let Ok(buf) = self.send_ok(BiosCmd::Default, opcode::FAN_GET_LEVEL_V2, Some(&[0; 4]), 128) {
                if buf.len() >= 2 && (buf[0] > 0 || buf[1] > 0) {
                    return Ok((buf[0], buf[1]));
                }
            }
        }
        let buf = self.send_ok(BiosCmd::Default, opcode::FAN_GET_LEVEL, Some(&[0; 4]), 128)?;
        if buf.len() < 2 {
            return Err(WmiError::Com("FanLevel buffer < 2 bytes".into()));
        }
        Ok((buf[0], buf[1]))
    }

    pub fn get_fan_rpms(&self) -> Result<(u16, u16), WmiError> {
        if self.capabilities.supports_direct_rpm_v2 {
            if let Ok(buf) = self.send_ok(BiosCmd::Default, opcode::FAN_GET_RPM_V2, Some(&[0; 4]), 128) {
                if let Some(rpms) = parse_fan_rpm_buffer(&buf) {
                    return Ok(rpms);
                }
            }
        }
        let (f1, f2) = self.get_fan_levels()?;
        Ok((u16::from(f1) * 100, u16::from(f2) * 100))
    }

    /// Reads both fan levels and RPMs in a single WMI call on V1 boards (halves WMI polling load).
    pub fn get_fan_levels_and_rpms(&self) -> Result<((u8, u8), (u16, u16)), WmiError> {
        let levels = self.get_fan_levels()?;
        if self.capabilities.supports_direct_rpm_v2 {
            if let Ok(buf) = self.send_ok(BiosCmd::Default, opcode::FAN_GET_RPM_V2, Some(&[0; 4]), 128) {
                if let Some(rpms) = parse_fan_rpm_buffer(&buf) {
                    return Ok((levels, rpms));
                }
            }
        }
        Ok((levels, (u16::from(levels.0) * 100, u16::from(levels.1) * 100)))
    }

    /// Arms / refreshes HP BIOS's ~120s software fan control window on 2023+ OMEN/Victus boards.
    /// Skipped on `8C2F` BIOS `F.08` (`victus_tachometer`) where `0x10` is replaced by `0x11`.
    pub fn arm_fan_control(&self) {
        if !self.capabilities.quirks.victus_tachometer {
            let _ = self.send_raw(BiosCmd::Default, opcode::FAN_GET_COUNT, Some(&[0; 4]), 4);
        }
    }

    fn try_fan_mode_wire(&self, wire: u8) -> Result<(), WmiError> {
        let payload = [0xFF, wire, 0x00, 0x00];
        self.send_ok(BiosCmd::Default, opcode::FAN_MODE_SET, Some(&payload), 0)?;
        Ok(())
    }

    pub fn set_fan_mode(&self, mode: FanMode) -> Result<(), WmiError> {
        let policy = self.capabilities.thermal_policy;
        let style = self.capabilities.quirks.thermal_style;
        let primary_wire = mode.wire_byte_for_style(policy, style);
        match self.try_fan_mode_wire(primary_wire) {
            Ok(()) => Ok(()),
            Err(WmiError::BiosReturnCode { cmd, op, code }) => {
                // Fallback 1: alternate V0/V1 table if primary wire byte was rejected by BIOS.
                let alt_wire = if style != ThermalProfileStyle::Standard {
                    mode.wire_byte(policy)
                } else {
                    mode.wire_byte(ThermalPolicyVersion::V0)
                };
                if alt_wire != primary_wire && self.try_fan_mode_wire(alt_wire).is_ok() {
                    return Ok(());
                }
                // Fallback 2: Some firmwares do not implement Cool (0x50/0x02/0x03); fall back to Default.
                if mode == FanMode::Cool {
                    let def_wire = FanMode::Default.wire_byte_for_style(policy, style);
                    if self.try_fan_mode_wire(def_wire).is_ok() {
                        return Ok(());
                    }
                }
                Err(WmiError::BiosReturnCode { cmd, op, code })
            }
            Err(e) => Err(e),
        }
    }

    /// Reads GPU power parameters (`[ctgp, ppab, dstate, slowdown_temp]`) via BIOS `0x21` (never wakes dGPU).
    pub fn get_gpu_power_mode(&self) -> Result<[u8; 4], WmiError> {
        let buf = self.send_ok(BiosCmd::Default, opcode::GPU_GET_POWER, Some(&[0; 4]), 4)?;
        if buf.len() < 4 {
            return Err(WmiError::Com("GpuPower buffer < 4 bytes".into()));
        }
        Ok([buf[0], buf[1], buf[2], buf[3]])
    }

    /// Updates BIOS GPU cTGP + PPAB power allocation via `0x22` while preserving `dstate` and `slowdown_temp`.
    /// Required on HP Victus-S (`8BD4`, etc.) to differentiate Silent (`0,0`), Balanced (`0,1`), and Performance (`1,1`).
    pub fn set_gpu_power_mode(&self, ctgp: bool, ppab: bool) -> Result<(), WmiError> {
        let (dstate, peak_temp) = match self.get_gpu_power_mode() {
            Ok([_, _, ds, temp]) => {
                let valid_ds = if ds == 0 { 1 } else { ds };
                let valid_temp = if (60..=100).contains(&temp) { temp } else { 87 };
                (valid_ds, valid_temp)
            }
            Err(_) => (1, 87),
        };
        let payload = [u8::from(ctgp), u8::from(ppab), dstate, peak_temp];
        self.send_ok(BiosCmd::Default, opcode::GPU_SET_POWER, Some(&payload), 0)?;
        Ok(())
    }

    pub fn set_fan_level(&self, fan1: u8, fan2: u8) -> Result<(), WmiError> {
        self.arm_fan_control();
        let payload = [fan1, fan2, 0x00, 0x00];
        self.send_ok(BiosCmd::Default, opcode::FAN_SET_LEVEL, Some(&payload), 0)?;
        Ok(())
    }

    pub fn set_fan_max(&self, enabled: bool) -> Result<(), WmiError> {
        // Always pre-arm with 0x10 (both ON and OFF) so 2023+ Victus-S / 8BD4 BIOS never drops 0x27 [0].
        self.arm_fan_control();
        let payload = [u8::from(enabled), 0x00, 0x00, 0x00];
        self.send_ok(BiosCmd::Default, opcode::FAN_MAX_SET, Some(&payload), 0)?;
        Ok(())
    }

    pub fn get_fan_max(&self) -> Result<bool, WmiError> {
        let buf = self.send_ok(BiosCmd::Default, opcode::FAN_MAX_GET, Some(&[0; 4]), 4)?;
        Ok(buf.first().copied().unwrap_or(0) != 0)
    }

    pub fn extend_fan_countdown(&self, target_levels: Option<(u8, u8)>) -> Result<(), WmiError> {
        self.arm_fan_control();
        if let Some((f1, f2)) = target_levels {
            if self.set_fan_level(f1, f2).is_ok() {
                return Ok(());
            }
        } else if let Ok((f1, f2)) = self.get_fan_levels() {
            if self.set_fan_level(f1, f2).is_ok() {
                return Ok(());
            }
        }
        self.send_ok(BiosCmd::Default, opcode::IDLE_SET, Some(&[0, 0, 0, 0]), 0)?;
        Ok(())
    }

    /// Safe Auto-Fan handback for normal exit (`Drop`), panic hook, or returning to BIOS auto.
    /// Respects board quirks: on V1 / `8BD4`, breaks the MaxFan 5500 RPM latch with a safe
    /// `SetFanLevel(20, 20)` transition (never `(0, 0)` which can stall fans at 0 RPM on `8BD4`).
    pub fn restore_auto_fan(&self, was_max_active: bool) -> Result<(), WmiError> {
        self.restore_auto_fan_mode(FanMode::Default, was_max_active, true)
    }

    /// Releases MaxFan and toggles BIOS thermal mode (`opposite -> target`) when transitioning
    /// directly into a software curve (caller immediately applies target `SetFanLevel`, so no
    /// redundant intermediate nudge or duplicate `SetFanMode` is needed).
    pub fn clear_max_for_curve(&self, target_mode: FanMode) -> Result<(), WmiError> {
        if self.identity.is_desktop || !self.is_available() {
            return Ok(());
        }
        let _ = self.set_fan_max(false);
        thread::sleep(Duration::from_millis(50));

        let opposite = if target_mode == FanMode::Performance {
            FanMode::Default
        } else {
            FanMode::Performance
        };
        let _ = self.set_fan_mode(opposite);
        thread::sleep(Duration::from_millis(60));
        let mode_res = self.set_fan_mode(target_mode);
        thread::sleep(Duration::from_millis(50));
        mode_res
    }

    /// Breaks an HP V1 / Victus-S (`8BD4`) EC high-RPM / MaxFan latch (`5000–5500 RPM` stuck state)
    /// using the verified recovery sequence:
    /// 1. Pre-armed `SetFanMax(false)` (`0x10` + `0x27 [0]`).
    /// 2. Thermal mode toggle (`opposite -> target`) so EC never treats `0x00 -> 0x00` as a no-op.
    /// 3. Apply `target_level` (when returning to a profile curve) or a safe temp-aware nudge + `target_mode`
    ///    (when handing back to BIOS Auto on exit, never sending `(0, 0)` on `8BD4`).
    pub fn unstick_high_rpm_latch(
        &self,
        target_mode: FanMode,
        target_level: Option<u8>,
    ) -> Result<(), WmiError> {
        if self.identity.is_desktop || !self.is_available() {
            return Ok(());
        }

        let _ = self.set_fan_max(false);
        thread::sleep(Duration::from_millis(60));

        // Toggle opposite thermal mode first so Victus-S EC (where Silent & Balanced both use 0x00)
        // is forced to re-evaluate its thermal state machine instead of ignoring a duplicate byte.
        let opposite = if target_mode == FanMode::Performance {
            FanMode::Default
        } else {
            FanMode::Performance
        };
        let _ = self.set_fan_mode(opposite);
        thread::sleep(Duration::from_millis(80));
        let mode_res = self.set_fan_mode(target_mode);
        thread::sleep(Duration::from_millis(80));

        if let Some(lvl) = target_level {
            let safe_lvl = lvl.max(10);
            let _ = self.set_fan_level(safe_lvl, safe_lvl);
            thread::sleep(Duration::from_millis(50));
        } else if !self.capabilities.thermal_policy.is_v2_or_newer() {
            let nudge = match self.get_cpu_temp().unwrap_or(55) {
                t if t >= 85 => 42,
                t if t >= 75 => 35,
                t if t >= 60 => 26,
                _ => 20,
            };
            let _ = self.set_fan_level(nudge, nudge);
            thread::sleep(Duration::from_millis(60));
            let _ = self.set_fan_mode(target_mode);
        }

        mode_res
    }

    pub fn restore_auto_fan_mode(
        &self,
        target_mode: FanMode,
        was_max_active: bool,
        was_manual_active: bool,
    ) -> Result<(), WmiError> {
        if self.identity.is_desktop {
            return Ok(());
        }
        if !self.is_available() {
            return Err(WmiError::Unavailable("WMI unavailable during auto handback".into()));
        }

        // Also check live hardware state so exiting/Auto recovers even if software flags drifted
        // or the EC latched itself into a 5000-5500 RPM thermal emergency state.
        let hw_max = self.get_fan_max().unwrap_or(false);
        let hw_high = self
            .get_fan_levels()
            .map(|(f1, f2)| f1 >= 36 || f2 >= 36)
            .unwrap_or(false);
        let exiting_max = was_max_active || hw_max;

        if exiting_max || hw_high {
            return self.unstick_high_rpm_latch(target_mode, None);
        }

        // 1. Clear MaxFan / manual EC override flag first (pre-armed).
        if was_manual_active {
            let _ = self.set_fan_max(false);
            thread::sleep(Duration::from_millis(50));
        }

        // 2. Toggle opposite mode -> target mode so Victus-S EC drops any lingering manual state.
        if was_manual_active {
            let opposite = if target_mode == FanMode::Performance {
                FanMode::Default
            } else {
                FanMode::Performance
            };
            let _ = self.set_fan_mode(opposite);
            thread::sleep(Duration::from_millis(60));
        }
        let mode_res = self.set_fan_mode(target_mode);
        thread::sleep(Duration::from_millis(50));

        // 3. Only clear manual floor with (0, 0) on boards where it is verified NOT to stall fans at 0 RPM.
        if !self.capabilities.thermal_policy.is_v2_or_newer()
            && was_manual_active
            && self.capabilities.quirks.allow_v1_floor_clear
        {
            let _ = self.set_fan_level(0, 0);
            thread::sleep(Duration::from_millis(50));
            let _ = self.set_fan_mode(target_mode);
        }

        mode_res
    }

    pub fn get_bios_temp(&self, sensor_index: u8) -> Result<Option<u8>, WmiError> {
        let payload = [sensor_index, 0, 0, 0];
        let buf = self.send_ok(BiosCmd::Default, opcode::TEMP_GET, Some(&payload), 4)?;
        let temp = buf.first().copied().unwrap_or(0);
        if (1..110).contains(&temp) {
            Ok(Some(temp))
        } else {
            Ok(None)
        }
    }

    /// Reads CPU temperature using the most accurate zero-driver source available:
    /// 1. Core Temp shared memory (`CoreTempMappingObject`) if Core Temp is running (exact highest core die °C).
    /// 2. Windows `MSAcpi_ThermalZoneTemperature` (`\_TZ.TSZ0` etc., tracks CPU die within ~1-2°C).
    /// 3. HP BIOS `TEMP_GET(0)`, then `TEMP_GET(1)` as fallbacks when ACPI is unavailable.
    ///
    /// Using strict priority (instead of `max(t0, t1, acpi)`) prevents inflated/lagging EC board
    /// sensors from skewing the CPU reading by +8-10°C above actual core temperatures.
    pub fn get_cpu_temp(&self) -> Option<u8> {
        #[cfg(windows)]
        if let Some(ct) = win_com::read_core_temp_shm_c() {
            return Some(ct);
        }

        #[cfg(windows)]
        if let Some(acpi) = self
            .backend
            .as_ref()
            .and_then(|b| b.query_acpi_max_temp_c())
            .filter(|&t| (20..=108).contains(&t))
        {
            return Some(acpi);
        }

        self.get_bios_temp(0)
            .ok()
            .flatten()
            .filter(|&t| (20..=108).contains(&t))
            .or_else(|| {
                self.get_bios_temp(1)
                    .ok()
                    .flatten()
                    .filter(|&t| (20..=108).contains(&t))
            })
    }

    pub fn get_gpu_mode(&self) -> Result<Option<GpuMode>, WmiError> {
        match self.capabilities.mux_backend {
            MuxBackend::WmiBios52 => {
                let buf = self.send_ok(BiosCmd::Legacy, opcode::GPU_MODE, None, 4)?;
                Ok(buf.first().copied().and_then(GpuMode::decode))
            }
            // HP BIOS MUX setting only takes effect after reboot, so startup probe value stays accurate
            // without spawning an expensive WMI table scan on every window open.
            MuxBackend::HpBiosSetting => Ok(self.capabilities.initial_mux_mode),
            MuxBackend::None => Ok(None),
        }
    }

    pub fn set_gpu_mode(&self, mode: GpuMode) -> Result<(), WmiError> {
        match self.capabilities.mux_backend {
            MuxBackend::WmiBios52 => {
                let payload = [mode as u8, 0, 0, 0];
                self.send_ok(BiosCmd::GpuMode, opcode::GPU_MODE, Some(&payload), 0)?;
                Ok(())
            }
            MuxBackend::HpBiosSetting => {
                #[cfg(windows)]
                {
                    let name = self
                        .capabilities
                        .mux_setting_name
                        .as_deref()
                        .unwrap_or("GPU Mode");
                    win_com::set_hp_bios_mux_setting(name, mode.bios_setting_value())
                }
                #[cfg(not(windows))]
                Err(WmiError::Unsupported("Windows only".into()))
            }
            MuxBackend::None => Err(WmiError::Unsupported(
                "MUX switch not supported on this board".into(),
            )),
        }
    }

    pub fn set_keyboard_backlight(&self, enabled: bool) -> Result<(), WmiError> {
        let val = if enabled { 0xE4 } else { 0x64 };
        self.set_keyboard_brightness(val)
    }

    pub fn set_keyboard_brightness(&self, raw_byte: u8) -> Result<(), WmiError> {
        let payload = [raw_byte, 0, 0, 0];
        self.send_ok(BiosCmd::Keyboard, opcode::KBD_BACKLIGHT_SET, Some(&payload), 0)?;
        Ok(())
    }

    pub fn set_keyboard_colors(
        &self,
        zone_colors: &[[u8; 3]],
        ensure_backlight_on: bool,
    ) -> Result<(), WmiError> {
        if ensure_backlight_on {
            let _ = self.set_keyboard_backlight(true);
            thread::sleep(Duration::from_millis(50));
        }
        let zone_count = match self.capabilities.keyboard_lighting {
            Some(t) if t.is_one_zone() && self.capabilities.quirks.one_zone_color_after_count => 1,
            _ => 4,
        };
        let table = build_color_table(zone_colors, zone_count, self.capabilities.quirks);
        self.send_ok(BiosCmd::Keyboard, opcode::KBD_COLOR_SET, Some(&table), 0)?;
        Ok(())
    }

    /// Generates a privacy-safe diagnostic text dump suitable for GitHub issues.
    /// Contains NO usernames, computer names, serial numbers, or local file paths.
    pub fn build_diagnostic_report(&self) -> String {
        let mut out = String::with_capacity(2048);
        let _ = writeln!(out, "=== Omenway Diagnostic Report (Privacy-Safe) ===");
        let _ = writeln!(out, "App Version   : {}", env!("CARGO_PKG_VERSION"));
        let _ = writeln!(out, "Manufacturer  : {}", self.identity.manufacturer);
        let _ = writeln!(out, "Model         : {}", self.identity.model);
        let _ = writeln!(out, "Board ID      : {}", self.identity.board_id);
        let _ = writeln!(out, "BIOS Version  : {}", self.identity.bios_version);
        let _ = writeln!(out, "Desktop Guard : {}", self.identity.is_desktop);
        if let (Some(profile), Some(kind)) = (self.capabilities.board_profile, self.capabilities.board_match) {
            let _ = writeln!(
                out,
                "Board Profile : {} [{}] ({}, match={})",
                profile.model_name,
                profile.board_id,
                profile.family.as_str(),
                kind.as_str()
            );
        } else {
            let _ = writeln!(
                out,
                "Board Profile : Unlisted (runtime read-only probe defaults; {} profiles in DB)",
                board_db::board_profile_count()
            );
        }
        let _ = writeln!(out);

        let c = &self.capabilities;
        let _ = writeln!(out, "--- Detected Capabilities ---");
        let _ = writeln!(out, "WMI Available      : {}", c.wmi_available);
        let _ = writeln!(out, "Thermal Policy     : {:?}", c.thermal_policy);
        let _ = writeln!(
            out,
            "Fan Count          : {} (firmware={})",
            c.fan_count, c.fan_count_from_firmware
        );
        let _ = writeln!(out, "Max Fan Level      : {}", c.max_fan_level);
        let _ = writeln!(out, "FanLevel (0x2D)    : {}", c.supports_fan_level);
        let _ = writeln!(out, "FanTable (0x2F)    : {}", c.supports_fan_table);
        let _ = writeln!(out, "MaxFan   (0x26)    : {}", c.supports_max_fan);
        let _ = writeln!(out, "DirectRPM V2 (0x38): {}", c.supports_direct_rpm_v2);
        let _ = writeln!(out, "BIOS Temps (0x23)  : {}", c.supports_bios_temps);
        let _ = writeln!(
            out,
            "MUX Backend        : {:?} (setting={:?})",
            c.mux_backend, c.mux_setting_name
        );
        let _ = writeln!(out, "Keyboard Lighting  : {:?}", c.keyboard_lighting);
        let _ = writeln!(
            out,
            "Board Quirks       : floor_clear={}, 1z_nopad={}, 4z_nopad={}, victus_tach={}, thermal_style={:?}, max_lvl={:?}, desktop_block={}",
            c.quirks.allow_v1_floor_clear,
            c.quirks.one_zone_color_after_count,
            c.quirks.four_zone_color_after_count,
            c.quirks.victus_tachometer,
            c.quirks.thermal_style,
            c.quirks.max_fan_level,
            c.quirks.fan_writes_blocked
        );
        let _ = writeln!(out);

        let _ = writeln!(out, "--- Read-Only WMI Probes ---");
        for p in &self.probes {
            let ret = p
                .return_code
                .map(|r| r.to_string())
                .unwrap_or_else(|| "ERR".into());
            let _ = writeln!(
                out,
                "{:<22} cmd={:#07X} op={:#04X} out={:<3} ret={:<3} hex=[{}] -> {}",
                p.label, p.cmd, p.opcode, p.out_size, ret, p.raw_hex, p.note
            );
        }

        let history = self.recent_history();
        let errors: Vec<_> = history.iter().filter(|h| !h.success).collect();
        if !errors.is_empty() {
            let _ = writeln!(out);
            let _ = writeln!(out, "--- Recent Non-Zero / Failed Commands ({}) ---", errors.len());
            for e in errors.iter().rev().take(15) {
                let _ = writeln!(
                    out,
                    "cmd={:#07X} op={:#04X} -> {}",
                    e.cmd, e.opcode, e.detail
                );
            }
        }
        out
    }
}

/// Emergency Auto-Fan handback callable from panic hook or exit handler without holding locks.
pub fn emergency_restore_auto_fan() {
    let wmi = HpWmiBios::open_and_probe();
    if wmi.is_available() {
        let was_max = wmi.get_fan_max().unwrap_or(false);
        let _ = wmi.restore_auto_fan(was_max);
    }
}

fn format_hex_preview(bytes: &[u8], max_len: usize) -> String {
    let mut s = String::new();
    for (i, b) in bytes.iter().take(max_len).enumerate() {
        if i > 0 {
            s.push(' ');
        }
        let _ = write!(s, "{b:02X}");
    }
    if bytes.len() > max_len {
        let _ = write!(s, " ...(+{})", bytes.len() - max_len);
    }
    s
}

fn read_hardware_identity() -> HardwareIdentity {
    #[cfg(windows)]
    {
        win_com::read_identity_from_registry()
    }
    #[cfg(not(windows))]
    {
        HardwareIdentity::default()
    }
}

/// Minimum byte length of Core Temp's `CORE_TEMP_SHARED_DATA` mapping
/// (`uiLoad[256]` + `uiTjMax[128]` + `uiCoreCnt` + `uiCPUCnt` + `fTemp[256]` +
///  4 floats + `sCPUName[100]` + `ucFahrenheit` + `ucDeltaToTjMax`).
const CORE_TEMP_MIN_BYTES: usize = 2686;

/// Parses Core Temp's `CORE_TEMP_SHARED_DATA` buffer and returns the highest valid core temp in °C.
pub fn parse_core_temp_shared_data(raw: &[u8]) -> Option<u8> {
    if raw.len() < CORE_TEMP_MIN_BYTES {
        return None;
    }
    let core_cnt = u32::from_le_bytes(raw[1536..1540].try_into().ok()?) as usize;
    if core_cnt == 0 {
        return None;
    }
    let n = core_cnt.min(256);
    let tj_max0 = u32::from_le_bytes(raw[1024..1028].try_into().ok()?) as f32;
    let is_fahrenheit = raw[2684] != 0;
    let is_delta = raw[2685] != 0;

    let mut max_c: Option<f32> = None;
    for i in 0..n {
        let off = 1544 + i * 4;
        let mut t = f32::from_le_bytes(raw[off..off + 4].try_into().ok()?);
        if !t.is_finite() {
            continue;
        }
        if is_delta {
            if !(60.0..=125.0).contains(&tj_max0) {
                continue;
            }
            t = tj_max0 - t;
        }
        if is_fahrenheit {
            t = (t - 32.0) * (5.0 / 9.0);
        }
        if (15.0..=115.0).contains(&t) {
            max_c = Some(max_c.map_or(t, |m| m.max(t)));
        }
    }

    max_c.map(|v| v.round().clamp(15.0, 115.0) as u8)
}

#[cfg(windows)]
mod win_com {
    use super::{
        parse_core_temp_shared_data, BiosCallOutput, HardwareIdentity, WmiError, BIOS_SIGN,
        CORE_TEMP_MIN_BYTES,
    };
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::sync::mpsc;
    use std::time::Duration;
    use windows::core::{BSTR, HSTRING, Interface, IUnknown, PCWSTR, VARIANT};
    use windows::Win32::Foundation::{CloseHandle, RPC_E_CHANGED_MODE, RPC_E_TOO_LATE};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoInitializeSecurity, CoSetProxyBlanket,
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
        RPC_C_AUTHN_LEVEL_DEFAULT, RPC_C_IMP_LEVEL_IMPERSONATE, SAFEARRAY,
    };
    use windows::Win32::System::Memory::{
        MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ,
    };
    use windows::Win32::System::Ole::{
        SafeArrayAccessData, SafeArrayCreateVector, SafeArrayDestroy, SafeArrayGetLBound,
        SafeArrayGetUBound, SafeArrayUnaccessData,
    };
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
        REG_DWORD, REG_SZ,
    };
    use windows::Win32::System::Variant::{VT_ARRAY, VT_I4, VT_UI1};
    use windows::Win32::System::Wmi::{
        IWbemClassObject, IWbemLocator, IWbemServices, WbemLocator,
        WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_FLAG_RETURN_WBEM_COMPLETE,
        WBEM_INFINITE,
    };

    const RPC_C_AUTHN_WINNT: u32 = 10;
    const RPC_C_AUTHZ_NONE: u32 = 0;

    enum WmiRequest {
        Invoke {
            cmd: u32,
            op: u32,
            in_data: Option<Vec<u8>>,
            out_size: u16,
            reply: mpsc::Sender<Result<BiosCallOutput, WmiError>>,
        },
        QueryAcpiMaxTemp {
            reply: mpsc::Sender<Option<u8>>,
        },
    }

    /// Runs all COM `IWbemServices` calls on a dedicated MTA thread so the UI main thread
    /// remains untouched for Slint/winit's STA `OleInitialize` apartment.
    pub struct WmiConnection {
        tx: mpsc::Sender<WmiRequest>,
    }

    struct RawWmiSession {
        services: IWbemServices,
        method_class: IWbemClassObject,
        data_in_class: IWbemClassObject,
        instance_relpath: BSTR,
        method_cache: HashMap<u16, (BSTR, IWbemClassObject)>,
    }

    fn ensure_com_init() -> Result<(), WmiError> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            if hr.is_err() && hr != RPC_E_CHANGED_MODE {
                return Err(WmiError::Com(format!("CoInitializeEx failed: {hr:?}")));
            }
            let sec = CoInitializeSecurity(
                None,
                -1,
                None,
                None,
                RPC_C_AUTHN_LEVEL_DEFAULT,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
                None,
            );
            if let Err(e) = sec {
                if e.code() != RPC_E_TOO_LATE {
                    return Err(WmiError::Com(format!("CoInitializeSecurity failed: {e}")));
                }
            }
        }
        Ok(())
    }

    fn connect_namespace(namespace: &str) -> Result<IWbemServices, WmiError> {
        ensure_com_init()?;
        unsafe {
            let locator: IWbemLocator =
                CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| WmiError::Com(format!("CoCreateInstance(WbemLocator): {e}")))?;

            let ns = BSTR::from(namespace);
            let services = locator
                .ConnectServer(&ns, &BSTR::new(), &BSTR::new(), &BSTR::new(), 0, &BSTR::new(), None)
                .map_err(|e| WmiError::Unavailable(format!("ConnectServer({namespace}): {e}")))?;

            CoSetProxyBlanket(
                &services,
                RPC_C_AUTHN_WINNT,
                RPC_C_AUTHZ_NONE,
                None,
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            )
            .map_err(|e| WmiError::Com(format!("CoSetProxyBlanket: {e}")))?;

            Ok(services)
        }
    }

    impl WmiConnection {
        pub fn connect() -> Result<Self, WmiError> {
            let (req_tx, req_rx) = mpsc::channel::<WmiRequest>();
            let (ready_tx, ready_rx) = mpsc::channel::<Result<(), WmiError>>();

            std::thread::Builder::new()
                .name("omenway-wmi-mta".into())
                .spawn(move || {
                    let mut session = match RawWmiSession::connect() {
                        Ok(s) => {
                            let _ = ready_tx.send(Ok(()));
                            s
                        }
                        Err(e) => {
                            let _ = ready_tx.send(Err(e));
                            return;
                        }
                    };
                    while let Ok(req) = req_rx.recv() {
                        match req {
                            WmiRequest::Invoke {
                                cmd,
                                op,
                                in_data,
                                out_size,
                                reply,
                            } => {
                                let res = session.invoke(cmd, op, in_data.as_deref(), out_size);
                                let _ = reply.send(res);
                            }
                            WmiRequest::QueryAcpiMaxTemp { reply } => {
                                let _ = reply.send(session.query_acpi_max_temp_c());
                            }
                        }
                    }
                })
                .map_err(|e| WmiError::Com(format!("spawn WMI MTA thread: {e}")))?;

            ready_rx
                .recv()
                .map_err(|_| WmiError::Com("WMI MTA worker terminated during init".into()))??;

            Ok(Self { tx: req_tx })
        }

        pub fn query_acpi_max_temp_c(&self) -> Option<u8> {
            let (reply_tx, reply_rx) = mpsc::channel();
            self.tx
                .send(WmiRequest::QueryAcpiMaxTemp { reply: reply_tx })
                .ok()?;
            reply_rx.recv_timeout(Duration::from_secs(2)).ok().flatten()
        }

        pub fn invoke(
            &self,
            cmd: u32,
            op: u32,
            in_data: Option<&[u8]>,
            out_size: u16,
        ) -> Result<BiosCallOutput, WmiError> {
            let (reply_tx, reply_rx) = mpsc::channel();
            self.tx
                .send(WmiRequest::Invoke {
                    cmd,
                    op,
                    in_data: in_data.map(|b| b.to_vec()),
                    out_size,
                    reply: reply_tx,
                })
                .map_err(|_| WmiError::Unavailable("WMI MTA worker disconnected".into()))?;
            reply_rx
                .recv_timeout(Duration::from_secs(4))
                .map_err(|e| match e {
                    mpsc::RecvTimeoutError::Timeout => {
                        WmiError::Com("WMI BIOS call timed out after 4s".into())
                    }
                    mpsc::RecvTimeoutError::Disconnected => {
                        WmiError::Unavailable("WMI MTA worker dropped reply".into())
                    }
                })?
        }
    }

    impl RawWmiSession {
        fn connect() -> Result<Self, WmiError> {
            let services = connect_namespace(r"root\wmi")?;

            unsafe {
                let mut method_class: Option<IWbemClassObject> = None;
                services
                    .GetObject(
                        &BSTR::from("hpqBIntM"),
                        Default::default(),
                        None,
                        Some(&mut method_class),
                        None,
                    )
                    .map_err(|e| WmiError::Unavailable(format!("GetObject(hpqBIntM): {e}")))?;
                let method_class = method_class
                    .ok_or_else(|| WmiError::Unavailable("hpqBIntM class missing".into()))?;

                let mut data_in_class: Option<IWbemClassObject> = None;
                services
                    .GetObject(
                        &BSTR::from("hpqBDataIn"),
                        Default::default(),
                        None,
                        Some(&mut data_in_class),
                        None,
                    )
                    .map_err(|e| WmiError::Unavailable(format!("GetObject(hpqBDataIn): {e}")))?;
                let data_in_class = data_in_class
                    .ok_or_else(|| WmiError::Unavailable("hpqBDataIn class missing".into()))?;

                let instance_relpath = find_hpqbintm_relpath(&services)?;

                Ok(Self {
                    services,
                    method_class,
                    data_in_class,
                    instance_relpath,
                    method_cache: HashMap::with_capacity(4),
                })
            }
        }

        fn invoke(
            &mut self,
            cmd: u32,
            op: u32,
            in_data: Option<&[u8]>,
            out_size: u16,
        ) -> Result<BiosCallOutput, WmiError> {
            unsafe {
                // 1. Spawn hpqBDataIn instance and fill properties
                let data_in = self
                    .data_in_class
                    .SpawnInstance(0)
                    .map_err(|e| WmiError::Com(format!("SpawnInstance(hpqBDataIn): {e}")))?;

                put_u8_array(&data_in, "Sign", &BIOS_SIGN)?;
                put_i32(&data_in, "Command", cmd as i32)?;
                put_i32(&data_in, "CommandType", op as i32)?;

                match in_data {
                    Some(bytes) if !bytes.is_empty() => {
                        put_i32(&data_in, "Size", bytes.len() as i32)?;
                        put_u8_array(&data_in, "hpqBData", bytes)?;
                    }
                    _ => {
                        put_i32(&data_in, "Size", 0)?;
                    }
                }

                // 2. Lookup or cache method BSTR & input signature for hpqBIOSInt{out_size}
                if !self.method_cache.contains_key(&out_size) {
                    let method_name = format!("hpqBIOSInt{out_size}");
                    let mut in_sig: Option<IWbemClassObject> = None;
                    let method_h = HSTRING::from(&method_name);
                    self.method_class
                        .GetMethod(PCWSTR(method_h.as_ptr()), 0, &mut in_sig, std::ptr::null_mut())
                        .map_err(|e| WmiError::Com(format!("GetMethod({method_name}): {e}")))?;
                    let in_sig = in_sig
                        .ok_or_else(|| WmiError::Com(format!("Missing InParams for {method_name}")))?;
                    self.method_cache
                        .insert(out_size, (BSTR::from(&method_name), in_sig));
                }
                let (method_bstr, in_sig) = self.method_cache.get(&out_size).unwrap();

                let in_params = in_sig
                    .SpawnInstance(0)
                    .map_err(|e| WmiError::Com(format!("SpawnInstance(InParams): {e}")))?;
                put_object(&in_params, "InData", &data_in)?;

                // 3. Execute method on hpqBIntM instance
                let mut out_params: Option<IWbemClassObject> = None;
                self.services
                    .ExecMethod(
                        &self.instance_relpath,
                        method_bstr,
                        WBEM_FLAG_RETURN_WBEM_COMPLETE,
                        None,
                        &in_params,
                        Some(&mut out_params),
                        None,
                    )
                    .map_err(|e| WmiError::Com(format!("ExecMethod(hpqBIOSInt{out_size}): {e}")))?;

                let out_params = out_params
                    .ok_or_else(|| WmiError::Com(format!("No OutParams from hpqBIOSInt{out_size}")))?;

                // 4. Extract OutData object -> rwReturnCode + Data
                let out_data_obj = get_object(&out_params, "OutData")?;
                let return_code = get_i32(&out_data_obj, "rwReturnCode")?;
                let data = if out_size > 0 && return_code == 0 {
                    get_u8_array(&out_data_obj, "Data").unwrap_or_else(|_| vec![0u8; out_size as usize])
                } else {
                    Vec::new()
                };

                Ok(BiosCallOutput { return_code, data })
            }
        }

        /// Queries `MSAcpi_ThermalZoneTemperature` on the active `root\wmi` connection.
        /// Returns the highest valid thermal zone in °C (`25..=108`), ignoring dead/stub zones.
        fn query_acpi_max_temp_c(&self) -> Option<u8> {
            unsafe {
                let enumerator = self
                    .services
                    .ExecQuery(
                        &BSTR::from("WQL"),
                        &BSTR::from("SELECT CurrentTemperature FROM MSAcpi_ThermalZoneTemperature"),
                        WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                        None,
                    )
                    .ok()?;

                let mut max_c: Option<u8> = None;
                loop {
                    let mut objs = [None; 1];
                    let mut returned = 0u32;
                    if enumerator.Next(WBEM_INFINITE, &mut objs, &mut returned).is_err()
                        || returned == 0
                    {
                        break;
                    }
                    if let Some(obj) = &objs[0] {
                        if let Ok(raw_dk) = get_i32(obj, "CurrentTemperature") {
                            let c = (i64::from(raw_dk) - 2732 + 5) / 10;
                            if (25..=108).contains(&c) {
                                let cu8 = c as u8;
                                max_c = Some(max_c.map_or(cu8, |m| m.max(cu8)));
                            }
                        }
                    }
                }
                max_c
            }
        }
    }

    /// Reads highest CPU core temperature (°C) from Core Temp's shared memory if running.
    /// Zero-driver, non-blocking (<0.05 ms), returns `None` immediately when Core Temp is closed.
    pub fn read_core_temp_shm_c() -> Option<u8> {
        for name in ["CoreTempMappingObject", r"Global\CoreTempMappingObject"] {
            let hname = HSTRING::from(name);
            let Ok(handle) = (unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, &hname) }) else {
                continue;
            };
            if handle.is_invalid() {
                continue;
            }
            let view = unsafe { MapViewOfFile(handle, FILE_MAP_READ, 0, 0, CORE_TEMP_MIN_BYTES) };
            let parsed = if !view.Value.is_null() {
                let slice =
                    unsafe { std::slice::from_raw_parts(view.Value as *const u8, CORE_TEMP_MIN_BYTES) };
                let res = parse_core_temp_shared_data(slice);
                unsafe {
                    let _ = UnmapViewOfFile(view);
                }
                res
            } else {
                None
            };
            unsafe {
                let _ = CloseHandle(handle);
            }
            if parsed.is_some() {
                return parsed;
            }
        }
        None
    }

    unsafe fn find_hpqbintm_relpath(services: &IWbemServices) -> Result<BSTR, WmiError> {
        let enumerator = unsafe {
            services
                .ExecQuery(
                    &BSTR::from("WQL"),
                    &BSTR::from("SELECT __RELPATH, InstanceName FROM hpqBIntM"),
                    WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                    None,
                )
                .map_err(|e| WmiError::Unavailable(format!("Query hpqBIntM: {e}")))?
        };

        let mut fallback: Option<BSTR> = None;
        loop {
            let mut objs = [None; 1];
            let mut returned = 0u32;
            let hr = unsafe { enumerator.Next(WBEM_INFINITE, &mut objs, &mut returned) };
            if hr.is_err() || returned == 0 {
                break;
            }
            if let Some(obj) = &objs[0] {
                let rel = unsafe { get_string(obj, "__RELPATH").ok() };
                let inst = unsafe { get_string(obj, "InstanceName").unwrap_or_default() };
                if let Some(rel_str) = rel {
                    if inst.contains(r"ACPI\PNP0C14\0_0") {
                        return Ok(BSTR::from(rel_str));
                    }
                    if fallback.is_none() {
                        fallback = Some(BSTR::from(rel_str));
                    }
                }
            }
        }
        fallback.ok_or_else(|| WmiError::Unavailable("No hpqBIntM instance found".into()))
    }

    unsafe fn put_i32(obj: &IWbemClassObject, name: &str, value: i32) -> Result<(), WmiError> {
        let var = VARIANT::from(value);
        let name_h = HSTRING::from(name);
        unsafe {
            obj.Put(PCWSTR(name_h.as_ptr()), 0, &var, 0)
                .map_err(|e| WmiError::Com(format!("Put({name}={value}): {e}")))
        }
    }

    unsafe fn put_bstr(obj: &IWbemClassObject, name: &str, value: &str) -> Result<(), WmiError> {
        let var = VARIANT::from(value);
        let name_h = HSTRING::from(name);
        unsafe {
            obj.Put(PCWSTR(name_h.as_ptr()), 0, &var, 0)
                .map_err(|e| WmiError::Com(format!("Put({name}): {e}")))
        }
    }

    unsafe fn put_u8_array(obj: &IWbemClassObject, name: &str, bytes: &[u8]) -> Result<(), WmiError> {
        unsafe {
            let psa = SafeArrayCreateVector(VT_UI1, 0, bytes.len() as u32);
            if psa.is_null() {
                return Err(WmiError::Com(format!("SafeArrayCreateVector({name}) failed")));
            }
            let mut raw_ptr: *mut c_void = std::ptr::null_mut();
            if let Err(e) = SafeArrayAccessData(psa, &mut raw_ptr) {
                let _ = SafeArrayDestroy(psa);
                return Err(WmiError::Com(format!("SafeArrayAccessData({name}): {e}")));
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), raw_ptr as *mut u8, bytes.len());
            let _ = SafeArrayUnaccessData(psa);

            let var = VARIANT::new();
            let raw = var.as_raw() as *const _ as *mut windows::core::imp::VARIANT;
            (*raw).Anonymous.Anonymous.vt = (VT_ARRAY | VT_UI1).0;
            (*raw).Anonymous.Anonymous.Anonymous.parray = psa.cast();

            let name_h = HSTRING::from(name);
            obj.Put(PCWSTR(name_h.as_ptr()), 0, &var, 0)
                .map_err(|e| WmiError::Com(format!("Put({name} u8[]): {e}")))
        }
    }

    unsafe fn put_object(
        obj: &IWbemClassObject,
        name: &str,
        value: &IWbemClassObject,
    ) -> Result<(), WmiError> {
        unsafe {
            let unk: IUnknown = value
                .cast()
                .map_err(|e| WmiError::Com(format!("cast IUnknown({name}): {e}")))?;
            let var = VARIANT::from(unk);
            let name_h = HSTRING::from(name);
            obj.Put(PCWSTR(name_h.as_ptr()), 0, &var, 0)
                .map_err(|e| WmiError::Com(format!("Put({name} obj): {e}")))
        }
    }

    unsafe fn get_variant(obj: &IWbemClassObject, name: &str) -> Result<VARIANT, WmiError> {
        let mut var = VARIANT::new();
        let name_h = HSTRING::from(name);
        unsafe {
            obj.Get(PCWSTR(name_h.as_ptr()), 0, &mut var, None, None)
                .map_err(|e| WmiError::Com(format!("Get({name}): {e}")))?;
        }
        Ok(var)
    }

    unsafe fn get_object(obj: &IWbemClassObject, name: &str) -> Result<IWbemClassObject, WmiError> {
        let var = unsafe { get_variant(obj, name)? };
        let unk = IUnknown::try_from(&var)
            .map_err(|e| WmiError::Com(format!("Expected IUnknown for {name}: {e}")))?;
        unk.cast::<IWbemClassObject>()
            .map_err(|e| WmiError::Com(format!("cast IWbemClassObject({name}): {e}")))
    }

    unsafe fn get_i32(obj: &IWbemClassObject, name: &str) -> Result<i32, WmiError> {
        let var = unsafe { get_variant(obj, name)? };
        if let Ok(v) = i32::try_from(&var) {
            return Ok(v);
        }
        if let Ok(v) = u32::try_from(&var) {
            return Ok(v as i32);
        }
        if let Ok(v) = i16::try_from(&var) {
            return Ok(i32::from(v));
        }
        if let Ok(v) = u16::try_from(&var) {
            return Ok(i32::from(v));
        }
        Err(WmiError::Com(format!("Unexpected numeric VARIANT for {name}")))
    }

    unsafe fn get_string(obj: &IWbemClassObject, name: &str) -> Result<String, WmiError> {
        let var = unsafe { get_variant(obj, name)? };
        let bstr = BSTR::try_from(&var)
            .map_err(|e| WmiError::Com(format!("Expected BSTR for {name}: {e}")))?;
        Ok(bstr.to_string())
    }

    unsafe fn get_u8_array(obj: &IWbemClassObject, name: &str) -> Result<Vec<u8>, WmiError> {
        let var = unsafe { get_variant(obj, name)? };
        unsafe {
            let inner = &var.as_raw().Anonymous.Anonymous;
            if inner.vt != (VT_ARRAY | VT_UI1).0 {
                return Err(WmiError::Com(format!(
                    "Expected VT_ARRAY|VT_UI1 for {name}, got {}",
                    inner.vt
                )));
            }
            let psa: *mut SAFEARRAY = inner.Anonymous.parray.cast();
            if psa.is_null() {
                return Ok(Vec::new());
            }
            let lbound = SafeArrayGetLBound(psa, 1)
                .map_err(|e| WmiError::Com(format!("SafeArrayGetLBound({name}): {e}")))?;
            let ubound = SafeArrayGetUBound(psa, 1)
                .map_err(|e| WmiError::Com(format!("SafeArrayGetUBound({name}): {e}")))?;
            if ubound < lbound {
                return Ok(Vec::new());
            }
            let len = (ubound - lbound + 1) as usize;
            let mut raw_ptr: *mut c_void = std::ptr::null_mut();
            SafeArrayAccessData(psa, &mut raw_ptr)
                .map_err(|e| WmiError::Com(format!("SafeArrayAccessData({name}): {e}")))?;
            let slice = std::slice::from_raw_parts(raw_ptr as *const u8, len);
            let out = slice.to_vec();
            let _ = SafeArrayUnaccessData(psa);
            Ok(out)
        }
    }

    /// Helper to run one-off COM WMI queries on a short-lived MTA thread so caller's apartment stays clean.
    fn run_on_mta<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        std::thread::Builder::new()
            .name("omenway-wmi-oneshot".into())
            .spawn(f)
            .ok()?
            .join()
            .ok()
    }

    /// Probes HP BIOS setting namespaces (`root\WMI` `HPBIOS_BIOSEnumeration` and
    /// `root\HP\InstrumentedBIOS` `HP_BIOSSetting`) for a GPU/MUX setting.
    pub fn probe_hp_bios_mux_setting() -> Option<(String, String, String)> {
        run_on_mta(probe_hp_bios_mux_setting_inner).flatten()
    }

    fn probe_hp_bios_mux_setting_inner() -> Option<(String, String, String)> {
        let candidates = [
            (r"root\WMI", "SELECT Name, CurrentValue FROM HPBIOS_BIOSEnumeration"),
            (
                r"root\HP\InstrumentedBIOS",
                "SELECT Name, Value FROM HP_BIOSSetting",
            ),
        ];

        for (ns, query) in candidates {
            let Ok(services) = connect_namespace(ns) else {
                continue;
            };
            let Ok(enumerator) = (unsafe {
                services.ExecQuery(
                    &BSTR::from("WQL"),
                    &BSTR::from(query),
                    WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                    None,
                )
            }) else {
                continue;
            };

            loop {
                let mut objs = [None; 1];
                let mut returned = 0u32;
                let hr = unsafe { enumerator.Next(WBEM_INFINITE, &mut objs, &mut returned) };
                if hr.is_err() || returned == 0 {
                    break;
                }
                if let Some(obj) = &objs[0] {
                    let name = unsafe { get_string(obj, "Name").unwrap_or_default() };
                    let upper = name.to_ascii_uppercase();
                    if upper.contains("GPU")
                        || upper.contains("GRAPHICS")
                        || upper.contains("OPTIMUS")
                        || upper.contains("HYBRID")
                    {
                        let val = unsafe {
                            get_string(obj, "CurrentValue")
                                .or_else(|_| get_string(obj, "Value"))
                                .unwrap_or_default()
                        };
                        return Some((ns.to_string(), name, val));
                    }
                }
            }
        }
        None
    }

    pub fn set_hp_bios_mux_setting(setting_name: &str, value: &str) -> Result<(), WmiError> {
        let s = setting_name.to_string();
        let v = value.to_string();
        run_on_mta(move || set_hp_bios_mux_setting_inner(&s, &v))
            .unwrap_or_else(|| Err(WmiError::Com("MTA worker thread panicked".into())))
    }

    fn set_hp_bios_mux_setting_inner(setting_name: &str, value: &str) -> Result<(), WmiError> {
        let namespaces = [
            (r"root\WMI", "HPBIOS_BIOSSettingInterface"),
            (r"root\HP\InstrumentedBIOS", "HP_BIOSSettingInterface"),
        ];

        let mut last_err = WmiError::Unsupported("No HP BIOS setting interface found".into());
        for (ns, class_name) in namespaces {
            let Ok(services) = connect_namespace(ns) else {
                continue;
            };
            unsafe {
                let mut class_obj: Option<IWbemClassObject> = None;
                if services
                    .GetObject(
                        &BSTR::from(class_name),
                        Default::default(),
                        None,
                        Some(&mut class_obj),
                        None,
                    )
                    .is_err()
                {
                    continue;
                }
                let Some(class_obj) = class_obj else {
                    continue;
                };

                let Ok(enumerator) = services.ExecQuery(
                    &BSTR::from("WQL"),
                    &BSTR::from(format!("SELECT __RELPATH FROM {class_name}")),
                    WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                    None,
                ) else {
                    continue;
                };
                let mut objs = [None; 1];
                let mut returned = 0u32;
                if enumerator
                    .Next(WBEM_INFINITE, &mut objs, &mut returned)
                    .is_err()
                    || returned == 0
                {
                    continue;
                }
                let Some(inst) = &objs[0] else {
                    continue;
                };
                let Ok(relpath) = get_string(inst, "__RELPATH") else {
                    continue;
                };

                let mut in_sig: Option<IWbemClassObject> = None;
                let method_h = HSTRING::from("SetBIOSSetting");
                if class_obj
                    .GetMethod(PCWSTR(method_h.as_ptr()), 0, &mut in_sig, std::ptr::null_mut())
                    .is_err()
                {
                    continue;
                }
                let Some(in_sig) = in_sig else {
                    continue;
                };
                let in_params = in_sig
                    .SpawnInstance(0)
                    .map_err(|e| WmiError::Com(format!("SpawnInstance(SetBIOSSetting): {e}")))?;

                put_bstr(&in_params, "Name", setting_name)?;
                put_bstr(&in_params, "Value", value)?;
                put_bstr(&in_params, "Password", "")?;

                let mut out_params: Option<IWbemClassObject> = None;
                match services.ExecMethod(
                    &BSTR::from(relpath),
                    &BSTR::from("SetBIOSSetting"),
                    WBEM_FLAG_RETURN_WBEM_COMPLETE,
                    None,
                    &in_params,
                    Some(&mut out_params),
                    None,
                ) {
                    Ok(()) => {
                        if let Some(out) = out_params {
                            let rc = get_i32(&out, "Return").unwrap_or(-1);
                            if rc == 0 {
                                return Ok(());
                            }
                            last_err = WmiError::BiosReturnCode {
                                cmd: 0,
                                op: 0x52,
                                code: rc,
                            };
                        }
                    }
                    Err(e) => {
                        last_err = WmiError::Com(format!("SetBIOSSetting({ns}): {e}"));
                    }
                }
            }
        }
        Err(last_err)
    }

    pub fn read_identity_from_registry() -> HardwareIdentity {
        let key_path = r"HARDWARE\DESCRIPTION\System\BIOS";
        let manufacturer = read_reg_sz(HKEY_LOCAL_MACHINE, key_path, "SystemManufacturer")
            .unwrap_or_else(|| "Unknown".into());
        let model = read_reg_sz(HKEY_LOCAL_MACHINE, key_path, "SystemProductName")
            .unwrap_or_else(|| "Unknown".into());
        let board_id = read_reg_sz(HKEY_LOCAL_MACHINE, key_path, "BaseBoardProduct")
            .unwrap_or_else(|| "Unknown".into());
        let bios_version = read_reg_sz(HKEY_LOCAL_MACHINE, key_path, "BIOSVersion")
            .unwrap_or_else(|| "Unknown".into());
        let reg_enclosure = read_reg_dword(HKEY_LOCAL_MACHINE, key_path, "EnclosureType")
            .map(|v| (v & 0x7F) as i32);
        let is_desktop = is_desktop_enclosure_code(reg_enclosure)
            || crate::hw::board_db::is_desktop_model_name(&model)
            || detect_is_desktop_chassis();

        HardwareIdentity {
            manufacturer,
            model,
            board_id,
            bios_version,
            is_desktop,
        }
    }

    fn is_desktop_enclosure_code(code: Option<i32>) -> bool {
        matches!(code, Some(3 | 4 | 5 | 6 | 7 | 13 | 15 | 16))
    }

    fn detect_is_desktop_chassis() -> bool {
        run_on_mta(detect_is_desktop_chassis_inner).unwrap_or(false)
    }

    fn detect_is_desktop_chassis_inner() -> bool {
        let Ok(services) = connect_namespace(r"root\cimv2") else {
            return false;
        };
        let Ok(enumerator) = (unsafe {
            services.ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from("SELECT ChassisTypes FROM Win32_SystemEnclosure"),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
        }) else {
            return false;
        };

        let mut objs = [None; 1];
        let mut returned = 0u32;
        if unsafe { enumerator.Next(WBEM_INFINITE, &mut objs, &mut returned) }.is_err()
            || returned == 0
        {
            return false;
        }
        let Some(obj) = &objs[0] else {
            return false;
        };

        unsafe {
            let Ok(var) = get_variant(obj, "ChassisTypes") else {
                return false;
            };
            let inner = &var.as_raw().Anonymous.Anonymous;
            // ChassisTypes is a uint16[] (arrives as VT_ARRAY | VT_I4 or VT_UI2).
            let vt_base = inner.vt & 0x0FFF;
            let psa: *mut SAFEARRAY = inner.Anonymous.parray.cast();
            if (inner.vt & VT_ARRAY.0) == 0 || psa.is_null() {
                return false;
            }
            let (Ok(lb), Ok(ub)) = (SafeArrayGetLBound(psa, 1), SafeArrayGetUBound(psa, 1)) else {
                return false;
            };
            if ub < lb {
                return false;
            }
            let len = (ub - lb + 1) as usize;
            let mut ptr: *mut c_void = std::ptr::null_mut();
            if SafeArrayAccessData(psa, &mut ptr).is_err() {
                return false;
            }
            let mut has_desktop = false;
            let mut has_laptop = false;
            for i in 0..len {
                let code: i32 = if vt_base == VT_I4.0 {
                    *(ptr as *const i32).add(i)
                } else {
                    i32::from(*(ptr as *const u16).add(i))
                };
                match code {
                    8 | 9 | 10 | 11 | 12 | 14 | 30 | 31 | 32 => has_laptop = true,
                    3 | 4 | 5 | 6 | 7 | 13 | 15 | 16 => has_desktop = true,
                    _ => {}
                }
            }
            let _ = SafeArrayUnaccessData(psa);
            has_desktop && !has_laptop
        }
    }

    fn read_reg_sz(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
        let subkey_h = HSTRING::from(subkey);
        let value_h = HSTRING::from(value_name);
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(root, PCWSTR(subkey_h.as_ptr()), 0, KEY_READ, &mut hkey).is_err() {
                return None;
            }
            let mut reg_type = REG_SZ;
            let mut byte_len = 0u32;
            let status = RegQueryValueExW(
                hkey,
                PCWSTR(value_h.as_ptr()),
                None,
                Some(&mut reg_type),
                None,
                Some(&mut byte_len),
            );
            if status.is_err() || byte_len == 0 {
                let _ = RegCloseKey(hkey);
                return None;
            }
            let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
            let status = RegQueryValueExW(
                hkey,
                PCWSTR(value_h.as_ptr()),
                None,
                Some(&mut reg_type),
                Some(buf.as_mut_ptr() as *mut u8),
                Some(&mut byte_len),
            );
            let _ = RegCloseKey(hkey);
            if status.is_err() {
                return None;
            }
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            Some(String::from_utf16_lossy(&buf[..end]).trim().to_string())
        }
    }

    fn read_reg_dword(root: HKEY, subkey: &str, value_name: &str) -> Option<u32> {
        let subkey_h = HSTRING::from(subkey);
        let value_h = HSTRING::from(value_name);
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(root, PCWSTR(subkey_h.as_ptr()), 0, KEY_READ, &mut hkey).is_err() {
                return None;
            }
            let mut reg_type = REG_DWORD;
            let mut value = 0u32;
            let mut byte_len = std::mem::size_of::<u32>() as u32;
            let status = RegQueryValueExW(
                hkey,
                PCWSTR(value_h.as_ptr()),
                None,
                Some(&mut reg_type),
                Some(&mut value as *mut u32 as *mut u8),
                Some(&mut byte_len),
            );
            let _ = RegCloseKey(hkey);
            if status.is_ok() && reg_type == REG_DWORD {
                Some(value)
            } else {
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_system_design_data_v1() {
        let mut raw = [0u8; 128];
        raw[0] = 0xE6; // 230W LE = 0x00E6
        raw[1] = 0x00;
        raw[3] = 0x01; // V1
        raw[4] = 0x01; // sw_fan_control
        raw[7] = 0x02;
        let d = SystemDesignData::decode(&raw).unwrap();
        assert_eq!(d.shipping_adapter_watts, 230);
        assert_eq!(d.thermal_policy, ThermalPolicyVersion::V1);
        assert!(d.sw_fan_control);
        assert!(!d.two_byte_pl4);
        assert_eq!(d.gpu_mode_switch_bits, 0x02);
    }

    #[test]
    fn decode_fan_table_stops_at_zero_row() {
        let data = [2u8, 0, 20, 22, 30, 45, 48, 46, 0, 0, 0, 55, 55, 52];
        let rows = decode_fan_table(&data).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].cpu_rpm_100, 20);
        assert_eq!(rows[1].gpu_rpm_100, 48);
    }

    #[test]
    fn parse_fan_rpm_le_and_be() {
        // LE: 2500 (0x09C4), 3100 (0x0C1C)
        assert_eq!(parse_fan_rpm_buffer(&[0xC4, 0x09, 0x1C, 0x0C]), Some((2500, 3100)));
        // BE when LE would exceed 8000: 2560 (0x0A00) -> LE is 0x000A (valid), test 0x0A28 (2600 BE, 10250 LE)
        assert_eq!(parse_fan_rpm_buffer(&[0x0A, 0x28, 0x0B, 0x28]), Some((2600, 2856)));
    }

    #[test]
    fn color_table_8bd4_uses_offset_1_no_pad() {
        let quirks = BoardQuirks::for_board("8BD4", "F.32");
        assert!(!quirks.allow_v1_floor_clear);
        assert!(quirks.one_zone_color_after_count);

        let table = build_color_table(&[[0x12, 0x34, 0x56]], 1, quirks);
        assert_eq!(table[0], 1);
        assert_eq!(&table[1..4], &[0x12, 0x34, 0x56]);
        assert_eq!(&table[25..28], &[0, 0, 0]);
    }

    #[test]
    fn color_table_standard_4zone_uses_offset_25() {
        let quirks = BoardQuirks::for_board("8A13", "F.20");
        let zones = [[1, 2, 3], [4, 5, 6], [7, 8, 9], [10, 11, 12]];
        let table = build_color_table(&zones, 4, quirks);
        assert_eq!(table[0], 4);
        assert_eq!(&table[1..25], &[0u8; 24]);
        assert_eq!(&table[25..37], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    }

    #[test]
    fn fan_mode_bytes_match_thermal_policy() {
        assert_eq!(FanMode::Default.wire_byte(ThermalPolicyVersion::V1), 0x30);
        assert_eq!(FanMode::Performance.wire_byte(ThermalPolicyVersion::V1), 0x31);
        assert_eq!(FanMode::Cool.wire_byte(ThermalPolicyVersion::V1), 0x50);
        assert_eq!(FanMode::Performance.wire_byte(ThermalPolicyVersion::V0), 0x01);

        // Victus-S (8BD4) uses 0x00 Default/Cool and 0x01 Performance
        let q = BoardQuirks::for_board("8BD4", "F.32");
        assert!(q.victus_s_thermal);
        assert_eq!(q.thermal_style, ThermalProfileStyle::VictusS);
        assert_eq!(FanMode::Default.wire_byte_for_board(ThermalPolicyVersion::V1, q.victus_s_thermal), 0x00);
        assert_eq!(FanMode::Cool.wire_byte_for_board(ThermalPolicyVersion::V1, q.victus_s_thermal), 0x00);
        assert_eq!(FanMode::Performance.wire_byte_for_board(ThermalPolicyVersion::V1, q.victus_s_thermal), 0x01);

        // Forced V0 boards (8607, 8746..874A) always use V0 bytes even if BIOS reports V1
        let q_v0 = BoardQuirks::for_board("8746", "F.10");
        assert_eq!(q_v0.thermal_style, ThermalProfileStyle::ForceV0);
        assert_eq!(FanMode::Default.wire_byte_for_style(ThermalPolicyVersion::V1, q_v0.thermal_style), 0x00);
        assert_eq!(FanMode::Performance.wire_byte_for_style(ThermalPolicyVersion::V1, q_v0.thermal_style), 0x01);
        assert_eq!(FanMode::Cool.wire_byte_for_style(ThermalPolicyVersion::V1, q_v0.thermal_style), 0x02);

        // Classic Victus boards (88F8, 8A25, 8A26, 88EE, 8A3D) use 0x03 for Cool/Quiet
        let q_vic = BoardQuirks::for_board("88F8", "F.20");
        assert_eq!(q_vic.thermal_style, ThermalProfileStyle::Victus);
        assert_eq!(FanMode::Default.wire_byte_for_style(ThermalPolicyVersion::V1, q_vic.thermal_style), 0x00);
        assert_eq!(FanMode::Performance.wire_byte_for_style(ThermalPolicyVersion::V1, q_vic.thermal_style), 0x01);
        assert_eq!(FanMode::Cool.wire_byte_for_style(ThermalPolicyVersion::V1, q_vic.thermal_style), 0x03);
    }

    #[test]
    fn board_quirks_cover_extended_omencore_and_desktop_safety() {
        // 8BCD: 4-zone no-pad RGB, max fan level 63, safe V1 floor clear
        let q_8bcd = BoardQuirks::for_board("8BCD", "F.12");
        assert!(q_8bcd.four_zone_color_after_count);
        assert!(q_8bcd.allow_v1_floor_clear);
        assert_eq!(q_8bcd.max_fan_level, Some(63));
        assert_eq!(q_8bcd.thermal_style, ThermalProfileStyle::Standard);

        // 8C9C: Victus-S + 1-zone no-pad RGB
        let q_8c9c = BoardQuirks::for_board("8C9C", "F.15");
        assert!(q_8c9c.victus_s_thermal);
        assert!(q_8c9c.one_zone_color_after_count);

        // 8C2F BIOS F.08: Victus tachometer quirk
        assert!(BoardQuirks::for_board("8C2F", "F.08").victus_tachometer);
        assert!(!BoardQuirks::for_board("8C2F", "F.12").victus_tachometer);

        // 8D87 OMEN MAX 16: max fan level 60; 8E10 OMEN 17: max fan level 45
        assert_eq!(BoardQuirks::for_board("8D87", "F.07").max_fan_level, Some(60));
        assert_eq!(BoardQuirks::for_board("8E10", "F.05").max_fan_level, Some(45));

        // Unknown board matching a model pattern stays conservative (no risky write quirks inherited)
        let q_pat = BoardQuirks::for_hardware("9999", "Victus by HP Gaming Laptop 16-s0999", "F.01");
        assert!(!q_pat.one_zone_color_after_count);
        assert!(!q_pat.allow_v1_floor_clear);
        assert_eq!(q_pat.thermal_style, ThermalProfileStyle::Standard);
        assert_eq!(q_pat.max_fan_level, None);

        // Desktop model name always blocks fan writes even for an unlisted desktop board ID
        let q_desk = BoardQuirks::for_hardware("8A96", "OMEN by HP 45L Gaming Desktop GT22-1xxx", "F.20");
        assert!(q_desk.fan_writes_blocked);
    }

    #[test]
    fn parse_core_temp_celsius_fahrenheit_and_delta() {
        let mut buf = vec![0u8; CORE_TEMP_MIN_BYTES];
        // TjMax[0] = 100
        buf[1024..1028].copy_from_slice(&100u32.to_le_bytes());
        // CoreCnt = 4
        buf[1536..1540].copy_from_slice(&4u32.to_le_bytes());
        // Celsius cores: 44.2, 46.7, 45.1, 44.9 -> max 46.7 -> 47
        for (i, v) in [44.2f32, 46.7, 45.1, 44.9].iter().enumerate() {
            buf[1544 + i * 4..1548 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        assert_eq!(parse_core_temp_shared_data(&buf), Some(47));

        // Fahrenheit: 113.0 F = 45.0 C
        buf[2684] = 1;
        for i in 0..4 {
            buf[1544 + i * 4..1548 + i * 4].copy_from_slice(&113.0f32.to_le_bytes());
        }
        assert_eq!(parse_core_temp_shared_data(&buf), Some(45));

        // Delta to TjMax (Celsius): 100 - 52 = 48 C
        buf[2684] = 0;
        buf[2685] = 1;
        for i in 0..4 {
            buf[1544 + i * 4..1548 + i * 4].copy_from_slice(&52.0f32.to_le_bytes());
        }
        assert_eq!(parse_core_temp_shared_data(&buf), Some(48));

        // Truncated or zero cores -> None
        assert_eq!(parse_core_temp_shared_data(&buf[..100]), None);
        buf[1536..1540].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(parse_core_temp_shared_data(&buf), None);
    }
}
