#![allow(dead_code)]

use std::collections::BTreeSet;
use std::sync::Mutex;
use sysinfo::System;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum GpuDisplayError {
    #[error("Display API error ({context}): code {code}")]
    DisplayApi { context: &'static str, code: i32 },
    #[error("Refresh rate {0} Hz is not supported on this panel")]
    UnsupportedRefreshRate(u32),
    #[error("NVML unavailable: {0}")]
    Nvml(String),
    #[error("Unsupported platform")]
    Unsupported,
}

/// PCI device power state from PnP manager (`CM_POWER_DATA.PD_MostRecentPowerState`).
/// Reading this NEVER wakes a sleeping Optimus/RTD3 dGPU!
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuPowerState {
    Unknown,
    D0,
    D1,
    D2,
    D3,
}

impl GpuPowerState {
    pub fn is_asleep(self) -> bool {
        self == Self::D3
    }

    pub fn parse_cm_power_data(buf: &[u8]) -> Self {
        if buf.len() < 8 {
            return Self::Unknown;
        }
        match u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]) {
            1 => Self::D0,
            2 => Self::D1,
            3 => Self::D2,
            4 => Self::D3,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DgpuWakeProcess {
    pub pid: u32,
    pub exe_name: String,
    pub vram_mb: u64,
    pub icon_data_uri: Option<String>,
}

#[derive(Debug, Clone)]
pub struct GpuTelemetry {
    pub power_state: GpuPowerState,
    pub nvml_available: bool,
    pub name: Option<String>,
    pub temp_c: Option<u8>,
    pub utilization_pct: Option<u8>,
    pub power_watts: Option<f32>,
    pub vram_used_mb: Option<u64>,
    pub vram_total_mb: Option<u64>,
    pub waking_processes: Vec<DgpuWakeProcess>,
}

impl Default for GpuTelemetry {
    fn default() -> Self {
        Self {
            power_state: GpuPowerState::Unknown,
            nvml_available: false,
            name: None,
            temp_c: None,
            utilization_pct: None,
            power_watts: None,
            vram_used_mb: None,
            vram_total_mb: None,
            waking_processes: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayInfo {
    pub device_name: String,
    pub is_internal_panel: bool,
    pub width: u32,
    pub height: u32,
    pub current_hz: u32,
    pub supported_hz: Vec<u32>,
}

impl DisplayInfo {
    pub fn min_hz(&self) -> u32 {
        self.supported_hz.first().copied().unwrap_or(self.current_hz)
    }

    pub fn max_hz(&self) -> u32 {
        self.supported_hz.last().copied().unwrap_or(self.current_hz)
    }

    pub fn low_preset_hz(&self) -> u32 {
        if self.supported_hz.contains(&60) {
            60
        } else {
            self.min_hz()
        }
    }
}

/// Idle-safe dGPU monitor:
/// - Always checks PnP `DEVPKEY_Device_PowerData` via `cfgmgr32.dll` FIRST (zero wakeups).
/// - Never initializes or polls NVML while dGPU is in `D3` (asleep).
/// - When awake (`D0`) and UI/consumer requests telemetry, reads temp/load/power/VRAM + active `.exe` list.
pub struct IdleSafeGpuMonitor {
    cached_instance_id: Mutex<Option<String>>,
    no_nvidia_adapter: Mutex<bool>,
    nvml: Mutex<Option<nvml_wrapper::Nvml>>,
    nvml_failed: Mutex<bool>,
}

impl Default for IdleSafeGpuMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl IdleSafeGpuMonitor {
    pub fn new() -> Self {
        Self {
            cached_instance_id: Mutex::new(None),
            no_nvidia_adapter: Mutex::new(false),
            nvml: Mutex::new(None),
            nvml_failed: Mutex::new(false),
        }
    }

    /// Reads dGPU power state from PnP manager without waking the GPU.
    pub fn probe_power_state(&self) -> GpuPowerState {
        #[cfg(windows)]
        {
            win_gpu::read_nvidia_power_state(&self.cached_instance_id, &self.no_nvidia_adapter)
        }
        #[cfg(not(windows))]
        {
            GpuPowerState::Unknown
        }
    }

    /// Samples dGPU telemetry ONLY if the GPU is awake (`D0`) — returns asleep state cleanly if `D3`.
    /// `include_processes`: query active graphics/compute `.exe` list (enable only when GPU tab / UI is open).
    pub fn sample_if_awake(&self, include_processes: bool) -> GpuTelemetry {
        let state = self.probe_power_state();
        if state.is_asleep() {
            return GpuTelemetry {
                power_state: GpuPowerState::D3,
                ..GpuTelemetry::default()
            };
        }

        // If no NVIDIA display adapter exists at all, skip NVML initialization.
        if self.no_nvidia_adapter.lock().map(|b| *b).unwrap_or(false) {
            return GpuTelemetry {
                power_state: state,
                ..GpuTelemetry::default()
            };
        }

        self.query_nvml(state, include_processes)
    }

    fn query_nvml(&self, state: GpuPowerState, include_processes: bool) -> GpuTelemetry {
        if self.nvml_failed.lock().map(|b| *b).unwrap_or(false) {
            return GpuTelemetry {
                power_state: state,
                ..GpuTelemetry::default()
            };
        }

        let mut guard = match self.nvml.lock() {
            Ok(g) => g,
            Err(_) => {
                return GpuTelemetry {
                    power_state: state,
                    ..GpuTelemetry::default()
                }
            }
        };

        if guard.is_none() {
            match nvml_wrapper::Nvml::init() {
                Ok(n) => *guard = Some(n),
                Err(_) => {
                    if let Ok(mut f) = self.nvml_failed.lock() {
                        *f = true;
                    }
                    return GpuTelemetry {
                        power_state: state,
                        ..GpuTelemetry::default()
                    };
                }
            }
        }

        let Some(nvml) = guard.as_ref() else {
            return GpuTelemetry {
                power_state: state,
                ..GpuTelemetry::default()
            };
        };

        let Ok(dev) = nvml.device_by_index(0) else {
            return GpuTelemetry {
                power_state: state,
                nvml_available: true,
                ..GpuTelemetry::default()
            };
        };

        let name = dev.name().ok();
        let temp_c = dev
            .temperature(nvml_wrapper::enum_wrappers::device::TemperatureSensor::Gpu)
            .ok()
            .and_then(|t| u8::try_from(t).ok());
        let utilization_pct = dev
            .utilization_rates()
            .ok()
            .and_then(|u| u8::try_from(u.gpu).ok());
        let power_watts = dev.power_usage().ok().map(|mw| mw as f32 / 1000.0);
        let (vram_used_mb, vram_total_mb) = match dev.memory_info() {
            Ok(mem) => (
                Some(mem.used / (1024 * 1024)),
                Some(mem.total / (1024 * 1024)),
            ),
            Err(_) => (None, None),
        };

        let mut waking_processes = Vec::new();
        if include_processes {
            let mut seen_pids = BTreeSet::new();
            let mut collect = |list: Vec<nvml_wrapper::struct_wrappers::device::ProcessInfo>| {
                for p in list {
                    if seen_pids.insert(p.pid) {
                        let vram_mb = match p.used_gpu_memory {
                            nvml_wrapper::enums::device::UsedGpuMemory::Used(b) => b / (1024 * 1024),
                            nvml_wrapper::enums::device::UsedGpuMemory::Unavailable => 0,
                        };
                        let (exe_name, icon_data_uri) = resolve_pid_exe_and_icon(p.pid);
                        waking_processes.push(DgpuWakeProcess {
                            pid: p.pid,
                            exe_name,
                            vram_mb,
                            icon_data_uri,
                        });
                    }
                }
            };
            if let Ok(gfx) = dev.running_graphics_processes() {
                collect(gfx);
            }
            if let Ok(comp) = dev.running_compute_processes() {
                collect(comp);
            }
            waking_processes.sort_by(|a, b| b.vram_mb.cmp(&a.vram_mb).then(a.exe_name.cmp(&b.exe_name)));
        }

        GpuTelemetry {
            power_state: state,
            nvml_available: true,
            name,
            temp_c,
            utilization_pct,
            power_watts,
            vram_used_mb,
            vram_total_mb,
            waking_processes,
        }
    }
}

/// Lightweight on-demand CPU & RAM sampler (only refreshes when UI is open).
pub struct SystemUsageMonitor {
    sys: System,
    last_cpu_refresh: std::time::Instant,
    last_cpu_pct: f32,
}

impl Default for SystemUsageMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemUsageMonitor {
    pub fn new() -> Self {
        let mut sys = System::new();
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        Self {
            sys,
            last_cpu_refresh: std::time::Instant::now(),
            last_cpu_pct: 0.0,
        }
    }

    pub fn sample(&mut self) -> (f32, f32, f32) {
        if self.last_cpu_refresh.elapsed() >= std::time::Duration::from_millis(250) {
            self.sys.refresh_cpu_usage();
            self.last_cpu_refresh = std::time::Instant::now();
            self.last_cpu_pct = self.sys.global_cpu_usage().clamp(0.0, 100.0);
        }
        self.sys.refresh_memory();
        let used_gb = self.sys.used_memory() as f32 / (1024.0 * 1024.0 * 1024.0);
        let total_gb = self.sys.total_memory() as f32 / (1024.0 * 1024.0 * 1024.0);
        (self.last_cpu_pct, used_gb, total_gb)
    }
}

/// Queries the built-in laptop panel (via Windows CCD API, fallback to primary display)
/// and enumerates its supported refresh rates.
pub fn query_primary_panel() -> Result<DisplayInfo, GpuDisplayError> {
    #[cfg(windows)]
    {
        win_display::query_panel_info()
    }
    #[cfg(not(windows))]
    {
        Err(GpuDisplayError::Unsupported)
    }
}

/// Applies the requested refresh rate (Hz) to the built-in panel using `ChangeDisplaySettingsExW`.
pub fn set_panel_refresh_rate(target_hz: u32) -> Result<DisplayInfo, GpuDisplayError> {
    #[cfg(windows)]
    {
        win_display::apply_refresh_rate(target_hz)
    }
    #[cfg(not(windows))]
    {
        let _ = target_hz;
        Err(GpuDisplayError::Unsupported)
    }
}

/// One-click toggle between 60 Hz (or lowest) and the panel's maximum supported refresh rate.
pub fn toggle_panel_refresh_rate() -> Result<DisplayInfo, GpuDisplayError> {
    let info = query_primary_panel()?;
    let low = info.low_preset_hz();
    let high = info.max_hz();
    if low == high {
        return Ok(info);
    }
    let next = if info.current_hz <= low + 5 { high } else { low };
    set_panel_refresh_rate(next)
}

/// Terminates a process by PID (like Task Manager "End task"), refusing critical Windows
/// system processes and Omenway itself to prevent accidental instability.
pub fn terminate_process_by_pid(pid: u32) -> Result<String, String> {
    if pid <= 4 {
        return Err("Refused: protected Windows system process.".into());
    }
    if pid == std::process::id() {
        return Err("Refused: cannot terminate Omenway itself.".into());
    }
    #[cfg(windows)]
    {
        win_gpu::terminate_pid(pid)
    }
    #[cfg(not(windows))]
    {
        Err("Windows only".into())
    }
}

fn resolve_pid_exe_and_icon(pid: u32) -> (String, Option<String>) {
    #[cfg(windows)]
    {
        match win_gpu::pid_to_exe_info(pid) {
            Some((name, full_path)) => {
                let icon = win_gpu::icon_data_uri_for_exe(&full_path);
                (name, icon)
            }
            None => (format!("PID {pid}"), None),
        }
    }
    #[cfg(not(windows))]
    {
        (format!("PID {pid}"), None)
    }
}

/// Encodes a small RGBA pixel buffer into an uncompressed `data:image/png;base64,...` URI
/// with zero external crate dependencies (used for cached 24x24 process icons).
fn encode_rgba_png_data_uri(width: u32, height: u32, rgba: &[u8]) -> String {
    let row_bytes = (width as usize) * 4;
    let stride = row_bytes + 1;
    let raw_len = stride * (height as usize);

    // Build zlib stream (CM=8, CINFO=7, FCHECK -> 0x78 0x01) with uncompressed DEFLATE stored blocks
    let mut zlib = Vec::with_capacity(raw_len + 32);
    zlib.push(0x78);
    zlib.push(0x01);

    let mut scanlines = Vec::with_capacity(raw_len);
    for y in 0..(height as usize) {
        scanlines.push(0u8); // filter type 0 (None)
        let start = y * row_bytes;
        scanlines.extend_from_slice(&rgba[start..start + row_bytes]);
    }

    let mut offset = 0usize;
    while offset < scanlines.len() {
        let remaining = scanlines.len() - offset;
        let block_len = remaining.min(65535);
        let is_final = offset + block_len >= scanlines.len();
        zlib.push(if is_final { 0x01 } else { 0x00 });
        let len_u16 = block_len as u16;
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&(!len_u16).to_le_bytes());
        zlib.extend_from_slice(&scanlines[offset..offset + block_len]);
        offset += block_len;
    }

    // Adler-32 checksum of uncompressed scanlines
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &b in &scanlines {
        s1 = (s1 + u32::from(b)) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    zlib.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    write_png_chunk(&mut png, b"IHDR", &ihdr);
    write_png_chunk(&mut png, b"IDAT", &zlib);
    write_png_chunk(&mut png, b"IEND", &[]);

    let mut out = String::with_capacity(22 + png.len() * 4 / 3 + 4);
    out.push_str("data:image/png;base64,");
    encode_base64_into(&png, &mut out);
    out
}

fn write_png_chunk(dst: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    dst.extend_from_slice(&(data.len() as u32).to_be_bytes());
    dst.extend_from_slice(kind);
    dst.extend_from_slice(data);
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in kind.iter().chain(data.iter()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    dst.extend_from_slice(&(!crc).to_be_bytes());
}

fn encode_base64_into(bytes: &[u8], out: &mut String) {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut i = 0;
    while i + 3 <= bytes.len() {
        let n = (u32::from(bytes[i]) << 16)
            | (u32::from(bytes[i + 1]) << 8)
            | u32::from(bytes[i + 2]);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push(TABLE[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = bytes.len() - i;
    if rem == 1 {
        let n = u32::from(bytes[i]) << 16;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem == 2 {
        let n = (u32::from(bytes[i]) << 16) | (u32::from(bytes[i + 1]) << 8);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push('=');
    }
}

#[cfg(windows)]
mod win_gpu {
    use super::{encode_rgba_png_data_uri, GpuPowerState};
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use windows::core::{GUID, HSTRING, PCWSTR, PWSTR};
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Get_DevNode_PropertyW, CM_Get_Device_ID_ListW, CM_Get_Device_ID_List_SizeW,
        CM_Locate_DevNodeW, CM_GETIDLIST_FILTER_ENUMERATOR, CM_GETIDLIST_FILTER_PRESENT,
        CM_LOCATE_DEVNODE_NORMAL, CR_SUCCESS,
    };
    use windows::Win32::Devices::Properties::{
        DEVPKEY_Device_ClassGuid, DEVPKEY_Device_PowerData, DEVPROPTYPE,
    };
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    };
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    };
    use windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON};
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyIcon, DrawIconEx, DI_MASK, DI_NORMAL, HICON,
    };

    // GUID_DEVCLASS_DISPLAY: 4d36e968-e325-11ce-bfc1-08002be10318
    const GUID_DEVCLASS_DISPLAY: GUID = GUID::from_u128(0x4d36e968_e325_11ce_bfc1_08002be10318);
    const NVIDIA_PREFIX: &str = r"PCI\VEN_10DE";

    pub fn read_nvidia_power_state(
        cached_id: &Mutex<Option<String>>,
        no_adapter: &Mutex<bool>,
    ) -> GpuPowerState {
        let Some(mut inst_id) = resolve_nvidia_display_instance(cached_id, no_adapter) else {
            return GpuPowerState::Unknown;
        };

        let mut state = read_devnode_power_state(&inst_id);
        if state == GpuPowerState::Unknown {
            // Re-resolve once in case of driver restart or MUX switch.
            if let Ok(mut g) = cached_id.lock() {
                *g = None;
            }
            if let Some(fresh) = resolve_nvidia_display_instance(cached_id, no_adapter) {
                inst_id = fresh;
                state = read_devnode_power_state(&inst_id);
            }
        }
        state
    }

    fn resolve_nvidia_display_instance(
        cached_id: &Mutex<Option<String>>,
        no_adapter: &Mutex<bool>,
    ) -> Option<String> {
        if let Ok(g) = cached_id.lock() {
            if let Some(ref id) = *g {
                return Some(id.clone());
            }
        }
        if no_adapter.lock().map(|b| *b).unwrap_or(false) {
            return None;
        }

        let ids = enumerate_present_pci_ids()?;
        let found = ids.into_iter().find(|id| {
            id.len() >= NVIDIA_PREFIX.len()
                && id[..NVIDIA_PREFIX.len()].eq_ignore_ascii_case(NVIDIA_PREFIX)
                && is_display_class(id)
        });

        match found {
            Some(id) => {
                if let Ok(mut g) = cached_id.lock() {
                    *g = Some(id.clone());
                }
                Some(id)
            }
            None => {
                if let Ok(mut b) = no_adapter.lock() {
                    *b = true;
                }
                None
            }
        }
    }

    fn enumerate_present_pci_ids() -> Option<Vec<String>> {
        let filter = HSTRING::from("PCI");
        let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
        unsafe {
            let mut len = 0u32;
            if CM_Get_Device_ID_List_SizeW(&mut len, PCWSTR(filter.as_ptr()), flags) != CR_SUCCESS
                || len == 0
            {
                return None;
            }
            let mut buf = vec![0u16; len as usize];
            if CM_Get_Device_ID_ListW(PCWSTR(filter.as_ptr()), &mut buf, flags) != CR_SUCCESS {
                return None;
            }
            let mut result = Vec::new();
            let mut start = 0usize;
            for (i, &ch) in buf.iter().enumerate() {
                if ch == 0 {
                    if i > start {
                        result.push(String::from_utf16_lossy(&buf[start..i]));
                    }
                    start = i + 1;
                }
            }
            Some(result)
        }
    }

    fn is_display_class(instance_id: &str) -> bool {
        let id_h = HSTRING::from(instance_id);
        unsafe {
            let mut dev_inst = 0u32;
            if CM_Locate_DevNodeW(
                &mut dev_inst,
                PCWSTR(id_h.as_ptr()),
                CM_LOCATE_DEVNODE_NORMAL,
            ) != CR_SUCCESS
            {
                return false;
            }
            let mut prop_type = DEVPROPTYPE(0);
            let mut buf = [0u8; 16];
            let mut size = buf.len() as u32;
            if CM_Get_DevNode_PropertyW(
                dev_inst,
                &DEVPKEY_Device_ClassGuid,
                &mut prop_type,
                Some(buf.as_mut_ptr()),
                &mut size,
                0,
            ) != CR_SUCCESS
                || size < 16
            {
                return false;
            }
            let guid = GUID::from_values(
                u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]),
                u16::from_le_bytes([buf[4], buf[5]]),
                u16::from_le_bytes([buf[6], buf[7]]),
                [
                    buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
                ],
            );
            guid == GUID_DEVCLASS_DISPLAY
        }
    }

    fn read_devnode_power_state(instance_id: &str) -> GpuPowerState {
        let id_h = HSTRING::from(instance_id);
        unsafe {
            let mut dev_inst = 0u32;
            if CM_Locate_DevNodeW(
                &mut dev_inst,
                PCWSTR(id_h.as_ptr()),
                CM_LOCATE_DEVNODE_NORMAL,
            ) != CR_SUCCESS
            {
                return GpuPowerState::Unknown;
            }
            let mut prop_type = DEVPROPTYPE(0);
            let mut buf = [0u8; 128];
            let mut size = buf.len() as u32;
            if CM_Get_DevNode_PropertyW(
                dev_inst,
                &DEVPKEY_Device_PowerData,
                &mut prop_type,
                Some(buf.as_mut_ptr()),
                &mut size,
                0,
            ) != CR_SUCCESS
            {
                return GpuPowerState::Unknown;
            }
            GpuPowerState::parse_cm_power_data(&buf[..(size as usize).min(buf.len())])
        }
    }

    const PROTECTED_SYSTEM_EXES: &[&str] = &[
        "system",
        "registry",
        "smss.exe",
        "csrss.exe",
        "wininit.exe",
        "services.exe",
        "lsass.exe",
        "lsaiso.exe",
        "winlogon.exe",
        "dwm.exe",
        "fontdrvhost.exe",
        "memory compression",
        "omenway.exe",
    ];

    static PID_INFO_CACHE: OnceLock<Mutex<HashMap<u32, (Instant, Option<(String, String)>)>>> =
        OnceLock::new();

    pub fn terminate_pid(pid: u32) -> Result<String, String> {
        let exe_name = pid_to_exe_info(pid)
            .map(|(n, _)| n)
            .unwrap_or_else(|| format!("PID {pid}"));
        let lower = exe_name.to_ascii_lowercase();
        if PROTECTED_SYSTEM_EXES.contains(&lower.as_str()) {
            return Err(format!("Refused: {exe_name} is a protected system process."));
        }
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE, false, pid)
                .map_err(|e| format!("Cannot open {exe_name} (PID {pid}): {e}"))?;
            let res = TerminateProcess(handle, 1);
            let _ = CloseHandle(handle);
            if let Some(cache) = PID_INFO_CACHE.get() {
                if let Ok(mut g) = cache.lock() {
                    g.remove(&pid);
                }
            }
            match res {
                Ok(()) => Ok(format!("Ended {exe_name} (PID {pid})")),
                Err(e) => Err(format!("Failed to end {exe_name} (PID {pid}): {e}")),
            }
        }
    }

    pub fn pid_to_exe_info(pid: u32) -> Option<(String, String)> {
        let cache = PID_INFO_CACHE.get_or_init(|| Mutex::new(HashMap::with_capacity(64)));
        if let Ok(guard) = cache.lock() {
            if let Some((ts, cached)) = guard.get(&pid) {
                if ts.elapsed() < Duration::from_secs(15) {
                    return cached.clone();
                }
            }
        }

        let resolved = unsafe {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
                .ok()
                .and_then(|handle| {
                    let mut buf = [0u16; 512];
                    let mut len = buf.len() as u32;
                    let ok = QueryFullProcessImageNameW(
                        handle,
                        PROCESS_NAME_WIN32,
                        PWSTR(buf.as_mut_ptr()),
                        &mut len,
                    )
                    .is_ok();
                    let _ = CloseHandle(handle);
                    if !ok || len == 0 {
                        return None;
                    }
                    let full = String::from_utf16_lossy(&buf[..len as usize]);
                    let name = full.rsplit('\\').next()?.to_string();
                    Some((name, full))
                })
        };

        if let Ok(mut guard) = cache.lock() {
            if guard.len() > 256 {
                let cutoff = Duration::from_secs(15);
                guard.retain(|_, (ts, _)| ts.elapsed() < cutoff);
            }
            guard.insert(pid, (Instant::now(), resolved.clone()));
        }
        resolved
    }

    pub fn icon_data_uri_for_exe(full_path: &str) -> Option<String> {
        static ICON_CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
        let cache = ICON_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        let key = full_path.to_ascii_lowercase();

        if let Ok(guard) = cache.lock() {
            if let Some(hit) = guard.get(&key) {
                return hit.clone();
            }
        }

        let extracted = unsafe { extract_exe_icon_data_uri(full_path) };

        if let Ok(mut guard) = cache.lock() {
            if guard.len() < 256 {
                guard.insert(key, extracted.clone());
            }
        }
        extracted
    }

    unsafe fn extract_exe_icon_data_uri(full_path: &str) -> Option<String> {
        const SIZE: i32 = 24;
        let path_h = HSTRING::from(full_path);
        unsafe {
            let mut shfi: SHFILEINFOW = zeroed();
            let ok = SHGetFileInfoW(
                PCWSTR(path_h.as_ptr()),
                FILE_ATTRIBUTE_NORMAL,
                Some(&mut shfi),
                size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON,
            );
            if ok == 0 || shfi.hIcon.0.is_null() {
                return None;
            }
            let hicon: HICON = shfi.hIcon;
            let result = render_hicon_to_png_uri(hicon, SIZE);
            let _ = DestroyIcon(hicon);
            result
        }
    }

    unsafe fn render_hicon_to_png_uri(hicon: HICON, size: i32) -> Option<String> {
        let px_count = (size as usize) * (size as usize);
        let byte_len = px_count * 4;
        unsafe {
            let hdc = CreateCompatibleDC(None);
            if hdc.0.is_null() {
                return None;
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: size,
                    biHeight: -size, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..zeroed()
                },
                ..zeroed()
            };

            let mut bits: *mut c_void = std::ptr::null_mut();
            let Ok(hbm) = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(hdc);
                return None;
            };
            if bits.is_null() {
                let _ = DeleteObject(hbm);
                let _ = DeleteDC(hdc);
                return None;
            }

            let old_obj = SelectObject(hdc, hbm);
            std::ptr::write_bytes(bits as *mut u8, 0, byte_len);

            let drew = DrawIconEx(hdc, 0, 0, hicon, size, size, 0, None, DI_NORMAL).is_ok();
            let mut rgba = vec![0u8; byte_len];
            let mut has_alpha = false;
            let mut has_rgb = false;

            if drew {
                let src = std::slice::from_raw_parts(bits as *const u8, byte_len);
                for i in 0..px_count {
                    let p = i * 4;
                    let b = src[p];
                    let g = src[p + 1];
                    let r = src[p + 2];
                    let a = src[p + 3];
                    if a != 0 {
                        has_alpha = true;
                    }
                    if r != 0 || g != 0 || b != 0 {
                        has_rgb = true;
                    }
                    rgba[p] = r;
                    rgba[p + 1] = g;
                    rgba[p + 2] = b;
                    rgba[p + 3] = a;
                }

                // Legacy non-32bit icons leave alpha=0; recover transparency from DI_MASK.
                if !has_alpha && has_rgb {
                    std::ptr::write_bytes(bits as *mut u8, 0xFF, byte_len);
                    if DrawIconEx(hdc, 0, 0, hicon, size, size, 0, None, DI_MASK).is_ok() {
                        let mask = std::slice::from_raw_parts(bits as *const u8, byte_len);
                        for i in 0..px_count {
                            let p = i * 4;
                            // Black pixel in mask = opaque icon pixel
                            if mask[p] == 0 && mask[p + 1] == 0 && mask[p + 2] == 0 {
                                rgba[p + 3] = 255;
                                has_alpha = true;
                            }
                        }
                    }
                }
            }

            let _ = SelectObject(hdc, old_obj);
            let _ = DeleteObject(hbm);
            let _ = DeleteDC(hdc);

            if !drew || (!has_alpha && !has_rgb) {
                return None;
            }
            Some(encode_rgba_png_data_uri(size as u32, size as u32, &rgba))
        }
    }
}

#[cfg(windows)]
mod win_display {
    use super::{DisplayInfo, GpuDisplayError};
    use std::collections::BTreeSet;
    use std::mem::{size_of, zeroed};
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Devices::Display::{
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
    };
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::Graphics::Gdi::{
        ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsW, CDS_TEST,
        CDS_UPDATEREGISTRY, DEVMODEW, DISPLAY_DEVICEW, DISPLAY_DEVICE_ACTIVE,
        DISPLAY_DEVICE_PRIMARY_DEVICE, DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY,
        ENUM_CURRENT_SETTINGS,
    };

    fn find_internal_panel_device_name() -> Option<String> {
        unsafe {
            let mut num_paths = 0u32;
            let mut num_modes = 0u32;
            if GetDisplayConfigBufferSizes(
                QDC_ONLY_ACTIVE_PATHS,
                &mut num_paths,
                &mut num_modes,
            ) != ERROR_SUCCESS
                || num_paths == 0
            {
                return None;
            }

            let mut paths = vec![zeroed::<DISPLAYCONFIG_PATH_INFO>(); num_paths as usize];
            let mut modes = vec![zeroed::<DISPLAYCONFIG_MODE_INFO>(); num_modes as usize];
            if QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut num_paths,
                paths.as_mut_ptr(),
                &mut num_modes,
                modes.as_mut_ptr(),
                None,
            ) != ERROR_SUCCESS
            {
                return None;
            }

            for path in paths.iter().take(num_paths as usize) {
                let tech = path.targetInfo.outputTechnology;
                let is_internal = tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
                    || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
                    || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS
                    || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED;
                if !is_internal {
                    continue;
                }

                let mut src_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                    header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                        size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                        adapterId: path.sourceInfo.adapterId,
                        id: path.sourceInfo.id,
                    },
                    viewGdiDeviceName: [0u16; 32],
                };
                if DisplayConfigGetDeviceInfo(&mut src_name.header) == 0 {
                    let end = src_name
                        .viewGdiDeviceName
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(src_name.viewGdiDeviceName.len());
                    let name = String::from_utf16_lossy(&src_name.viewGdiDeviceName[..end]);
                    if !name.is_empty() {
                        return Some(name);
                    }
                }
            }
            None
        }
    }

    fn find_primary_display_name() -> Option<String> {
        unsafe {
            let mut idx = 0u32;
            loop {
                let mut dev = DISPLAY_DEVICEW {
                    cb: size_of::<DISPLAY_DEVICEW>() as u32,
                    ..zeroed()
                };
                if !EnumDisplayDevicesW(None, idx, &mut dev, 0).as_bool() {
                    break;
                }
                let active = (dev.StateFlags & DISPLAY_DEVICE_ACTIVE) != 0;
                let primary = (dev.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE) != 0;
                if active && primary {
                    let end = dev
                        .DeviceName
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(dev.DeviceName.len());
                    return Some(String::from_utf16_lossy(&dev.DeviceName[..end]));
                }
                idx += 1;
            }
            None
        }
    }

    pub fn query_panel_info() -> Result<DisplayInfo, GpuDisplayError> {
        let (device_name, is_internal_panel) = match find_internal_panel_device_name() {
            Some(n) => (n, true),
            None => (
                find_primary_display_name().ok_or(GpuDisplayError::DisplayApi {
                    context: "EnumDisplayDevicesW",
                    code: -1,
                })?,
                false,
            ),
        };

        let dev_h = HSTRING::from(&device_name);
        unsafe {
            let mut current = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                ..zeroed()
            };
            if !EnumDisplaySettingsW(
                PCWSTR(dev_h.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut current,
            )
            .as_bool()
            {
                return Err(GpuDisplayError::DisplayApi {
                    context: "EnumDisplaySettingsW(current)",
                    code: -1,
                });
            }

            let width = current.dmPelsWidth;
            let height = current.dmPelsHeight;
            let bpp = current.dmBitsPerPel;
            let current_hz = current.dmDisplayFrequency;

            let mut rates = BTreeSet::new();
            if current_hz > 0 {
                rates.insert(current_hz);
            }
            let mut mode_num = 0u32;
            loop {
                let mut dm = DEVMODEW {
                    dmSize: size_of::<DEVMODEW>() as u16,
                    ..zeroed()
                };
                if !EnumDisplaySettingsW(
                    PCWSTR(dev_h.as_ptr()),
                    windows::Win32::Graphics::Gdi::ENUM_DISPLAY_SETTINGS_MODE(mode_num),
                    &mut dm,
                )
                .as_bool()
                {
                    break;
                }
                if dm.dmPelsWidth == width
                    && dm.dmPelsHeight == height
                    && dm.dmBitsPerPel == bpp
                    && dm.dmDisplayFrequency >= 40
                {
                    rates.insert(dm.dmDisplayFrequency);
                }
                mode_num += 1;
            }

            Ok(DisplayInfo {
                device_name,
                is_internal_panel,
                width,
                height,
                current_hz,
                supported_hz: rates.into_iter().collect(),
            })
        }
    }

    pub fn apply_refresh_rate(target_hz: u32) -> Result<DisplayInfo, GpuDisplayError> {
        let info = query_panel_info()?;
        if !info.supported_hz.contains(&target_hz) {
            return Err(GpuDisplayError::UnsupportedRefreshRate(target_hz));
        }
        if info.current_hz == target_hz {
            return Ok(info);
        }

        let dev_h = HSTRING::from(&info.device_name);
        unsafe {
            let mut dm = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                ..zeroed()
            };
            if !EnumDisplaySettingsW(
                PCWSTR(dev_h.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut dm,
            )
            .as_bool()
            {
                return Err(GpuDisplayError::DisplayApi {
                    context: "EnumDisplaySettingsW(apply)",
                    code: -1,
                });
            }

            dm.dmDisplayFrequency = target_hz;
            dm.dmFields = DM_DISPLAYFREQUENCY;

            let test_rc =
                ChangeDisplaySettingsExW(PCWSTR(dev_h.as_ptr()), Some(&dm), None, CDS_TEST, None);
            if test_rc != DISP_CHANGE_SUCCESSFUL {
                return Err(GpuDisplayError::DisplayApi {
                    context: "ChangeDisplaySettingsExW(CDS_TEST)",
                    code: test_rc.0,
                });
            }

            let apply_rc = ChangeDisplaySettingsExW(
                PCWSTR(dev_h.as_ptr()),
                Some(&dm),
                None,
                CDS_UPDATEREGISTRY,
                None,
            );
            if apply_rc != DISP_CHANGE_SUCCESSFUL {
                return Err(GpuDisplayError::DisplayApi {
                    context: "ChangeDisplaySettingsExW(CDS_UPDATEREGISTRY)",
                    code: apply_rc.0,
                });
            }
        }

        query_panel_info()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cm_power_data_states() {
        assert_eq!(GpuPowerState::parse_cm_power_data(&[0, 0, 0]), GpuPowerState::Unknown);
        let d0 = [56, 0, 0, 0, 1, 0, 0, 0];
        let d3 = [56, 0, 0, 0, 4, 0, 0, 0];
        assert_eq!(GpuPowerState::parse_cm_power_data(&d0), GpuPowerState::D0);
        assert_eq!(GpuPowerState::parse_cm_power_data(&d3), GpuPowerState::D3);
        assert!(GpuPowerState::D3.is_asleep());
        assert!(!GpuPowerState::D0.is_asleep());
    }

    #[test]
    fn display_info_hz_presets() {
        let info = DisplayInfo {
            device_name: r"\\.\DISPLAY1".into(),
            is_internal_panel: true,
            width: 1920,
            height: 1080,
            current_hz: 144,
            supported_hz: vec![60, 144],
        };
        assert_eq!(info.low_preset_hz(), 60);
        assert_eq!(info.max_hz(), 144);
    }

    #[test]
    fn terminate_blocks_system_and_self_pids() {
        assert!(terminate_process_by_pid(0).is_err());
        assert!(terminate_process_by_pid(4).is_err());
        assert!(terminate_process_by_pid(std::process::id()).is_err());
    }

    #[test]
    fn encode_rgba_png_data_uri_produces_valid_png_prefix() {
        let rgba = [255u8, 0, 128, 255, 0, 255, 64, 255, 10, 20, 30, 128, 0, 0, 0, 0];
        let uri = encode_rgba_png_data_uri(2, 2, &rgba);
        assert!(uri.starts_with("data:image/png;base64,iVBORw0KGgo"));
    }
}
