#![allow(dead_code)]

use crate::config::TurboBoostMode;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PowerError {
    #[error("Win32 power API error ({context}): code {code}")]
    Win32 { context: &'static str, code: u32 },
    #[error("Invalid GUID format: {0}")]
    InvalidGuid(String),
    #[error("No battery device detected")]
    NoBattery,
    #[error("Unsupported platform")]
    Unsupported,
}

/// Standard Windows power scheme GUIDs.
pub mod scheme_guid {
    pub const POWER_SAVER: &str = "a1841308-3541-4fab-bc81-f71556f20b4a";
    pub const BALANCED: &str = "381b4222-f694-41f0-9685-ff5bb260df2e";
    pub const HIGH_PERFORMANCE: &str = "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c";
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerSchemeInfo {
    pub guid: String,
    pub name: String,
    pub active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerSource {
    Ac,
    Battery,
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BatteryTelemetry {
    pub power_source: PowerSource,
    pub charge_percent: Option<u8>,
    pub charging: bool,
    pub discharging: bool,
    pub design_capacity_mwh: Option<u32>,
    pub full_charged_capacity_mwh: Option<u32>,
    pub remaining_capacity_mwh: Option<u32>,
    pub wear_level_pct: Option<f32>,
    /// Positive = charging (+W), negative = discharging (-W), 0.0 = idle/full.
    pub rate_watts: Option<f32>,
    pub voltage_mv: Option<u32>,
    pub cycle_count: Option<u32>,
}

pub fn compute_wear_level_pct(design_mwh: u32, full_mwh: u32) -> Option<f32> {
    if design_mwh == 0 {
        return None;
    }
    let ratio = full_mwh as f32 / design_mwh as f32;
    Some(((1.0 - ratio) * 100.0).clamp(0.0, 100.0))
}

pub fn decode_battery_rate_watts(raw_rate: i32, charging: bool, discharging: bool) -> Option<f32> {
    // Windows BATTERY_UNKNOWN_RATE = 0x80000000 (i32::MIN)
    if raw_rate == i32::MIN {
        return None;
    }
    let watts = raw_rate as f32 / 1000.0;
    if (discharging && watts > 0.0) || (charging && watts < 0.0) {
        Some(-watts)
    } else {
        Some(watts)
    }
}

pub fn get_active_power_scheme() -> Result<String, PowerError> {
    #[cfg(windows)]
    {
        win_impl::get_active_scheme_guid().map(win_impl::format_guid)
    }
    #[cfg(not(windows))]
    {
        Err(PowerError::Unsupported)
    }
}

pub fn set_active_power_scheme(guid_str: &str) -> Result<(), PowerError> {
    #[cfg(windows)]
    {
        let guid = win_impl::parse_guid(guid_str)?;
        win_impl::set_active_scheme_guid(&guid)
    }
    #[cfg(not(windows))]
    {
        let _ = guid_str;
        Err(PowerError::Unsupported)
    }
}

pub fn list_power_schemes() -> Result<Vec<PowerSchemeInfo>, PowerError> {
    #[cfg(windows)]
    {
        win_impl::list_schemes()
    }
    #[cfg(not(windows))]
    {
        Err(PowerError::Unsupported)
    }
}

/// Reads current CPU Turbo Boost mode (`PERFBOOSTMODE`) for `(AC, DC)` on the active scheme.
pub fn get_turbo_boost_mode() -> Result<(TurboBoostMode, TurboBoostMode), PowerError> {
    #[cfg(windows)]
    {
        win_impl::read_turbo_boost()
    }
    #[cfg(not(windows))]
    {
        Err(PowerError::Unsupported)
    }
}

/// Applies CPU Turbo Boost mode (`PERFBOOSTMODE`) to both AC and DC on the active Windows power scheme.
pub fn set_turbo_boost_mode(mode: TurboBoostMode) -> Result<(), PowerError> {
    #[cfg(windows)]
    {
        win_impl::write_turbo_boost(mode)
    }
    #[cfg(not(windows))]
    {
        let _ = mode;
        Err(PowerError::Unsupported)
    }
}

/// Reads AC/DC status, capacity, wear level, and instantaneous charge/discharge Watts via official Windows Battery APIs.
pub fn read_battery_telemetry() -> Result<BatteryTelemetry, PowerError> {
    #[cfg(windows)]
    {
        win_impl::read_battery()
    }
    #[cfg(not(windows))]
    {
        Err(PowerError::Unsupported)
    }
}

#[cfg(windows)]
mod win_impl {
    use super::{
        compute_wear_level_pct, decode_battery_rate_watts, BatteryTelemetry, PowerError,
        PowerSchemeInfo, PowerSource,
    };
    use crate::config::TurboBoostMode;
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use windows::core::{GUID, PCWSTR};
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces,
        SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE,
        DIGCF_PRESENT, HDEVINFO, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    };
    use windows::Win32::Foundation::{
        CloseHandle, LocalFree, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HANDLE,
        HLOCAL, INVALID_HANDLE_VALUE, WIN32_ERROR,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Power::{
        GetSystemPowerStatus, PowerEnumerate, PowerGetActiveScheme, PowerReadACValueIndex,
        PowerReadDCValueIndex, PowerReadFriendlyName, PowerSetActiveScheme,
        PowerWriteACValueIndex, PowerWriteDCValueIndex, ACCESS_SCHEME, BATTERY_CHARGING,
        BATTERY_DISCHARGING, BATTERY_INFORMATION, BATTERY_QUERY_INFORMATION,
        BATTERY_STATUS, BATTERY_WAIT_STATUS, BatteryInformation, IOCTL_BATTERY_QUERY_INFORMATION,
        IOCTL_BATTERY_QUERY_STATUS, IOCTL_BATTERY_QUERY_TAG, SYSTEM_POWER_STATUS,
    };

    // GUID_PROCESSOR_SETTINGS_SUBGROUP: 54533251-82be-4824-96c1-47b60b740d00
    const SUBGROUP_PROCESSOR: GUID = GUID::from_u128(0x54533251_82be_4824_96c1_47b60b740d00);
    // PERFBOOSTMODE: be337238-0d82-4146-a960-4f3749d470c7
    const SETTING_PERFBOOSTMODE: GUID = GUID::from_u128(0xbe337238_0d82_4146_a960_4f3749d470c7);
    // GUID_DEVCLASS_BATTERY / GUID_DEVICE_BATTERY: 72631e54-78a4-11d0-bcf7-00aa00b7b32a
    const GUID_DEVICE_BATTERY: GUID = GUID::from_u128(0x72631e54_78a4_11d0_bcf7_00aa00b7b32a);

    const BATTERY_CAPACITY_RELATIVE: u32 = 0x4000_0000;
    const BATTERY_UNKNOWN_CAPACITY: u32 = 0xFFFF_FFFF;
    const BATTERY_UNKNOWN_VOLTAGE: u32 = 0xFFFF_FFFF;

    pub fn format_guid(g: GUID) -> String {
        format!(
            "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            g.data1,
            g.data2,
            g.data3,
            g.data4[0],
            g.data4[1],
            g.data4[2],
            g.data4[3],
            g.data4[4],
            g.data4[5],
            g.data4[6],
            g.data4[7]
        )
    }

    pub fn parse_guid(s: &str) -> Result<GUID, PowerError> {
        let cleaned = s.trim().trim_start_matches('{').trim_end_matches('}');
        let hex: String = cleaned.chars().filter(|&c| c != '-').collect();
        if hex.len() != 32 {
            return Err(PowerError::InvalidGuid(s.to_string()));
        }
        let val = u128::from_str_radix(&hex, 16)
            .map_err(|_| PowerError::InvalidGuid(s.to_string()))?;
        Ok(GUID::from_u128(val))
    }

    pub fn get_active_scheme_guid() -> Result<GUID, PowerError> {
        unsafe {
            let mut ptr: *mut GUID = std::ptr::null_mut();
            let rc = PowerGetActiveScheme(None, &mut ptr);
            if rc != ERROR_SUCCESS || ptr.is_null() {
                return Err(PowerError::Win32 {
                    context: "PowerGetActiveScheme",
                    code: rc.0,
                });
            }
            let guid = *ptr;
            let _ = LocalFree(HLOCAL(ptr as *mut c_void));
            Ok(guid)
        }
    }

    pub fn set_active_scheme_guid(guid: &GUID) -> Result<(), PowerError> {
        unsafe {
            let rc = PowerSetActiveScheme(None, Some(guid));
            if rc != ERROR_SUCCESS {
                return Err(PowerError::Win32 {
                    context: "PowerSetActiveScheme",
                    code: rc.0,
                });
            }
        }
        Ok(())
    }

    pub fn list_schemes() -> Result<Vec<PowerSchemeInfo>, PowerError> {
        let active = get_active_scheme_guid().ok();
        let mut schemes = Vec::new();
        let mut index = 0u32;

        loop {
            let mut guid = GUID::zeroed();
            let mut buf_size = size_of::<GUID>() as u32;
            let rc = unsafe {
                PowerEnumerate(
                    None,
                    None,
                    None,
                    ACCESS_SCHEME,
                    index,
                    Some(&mut guid as *mut GUID as *mut u8),
                    &mut buf_size,
                )
            };
            if rc == ERROR_NO_MORE_ITEMS {
                break;
            }
            if rc != ERROR_SUCCESS {
                return Err(PowerError::Win32 {
                    context: "PowerEnumerate",
                    code: rc.0,
                });
            }

            let name = read_scheme_friendly_name(&guid).unwrap_or_else(|| format_guid(guid));
            schemes.push(PowerSchemeInfo {
                guid: format_guid(guid),
                name,
                active: active == Some(guid),
            });
            index += 1;
        }
        Ok(schemes)
    }

    fn read_scheme_friendly_name(scheme: &GUID) -> Option<String> {
        unsafe {
            let mut size = 0u32;
            let rc = PowerReadFriendlyName(None, Some(scheme), None, None, None, &mut size);
            if rc != ERROR_SUCCESS && rc != ERROR_MORE_DATA {
                return None;
            }
            if size == 0 {
                return None;
            }
            let mut buf = vec![0u8; size as usize];
            let rc = PowerReadFriendlyName(
                None,
                Some(scheme),
                None,
                None,
                Some(buf.as_mut_ptr()),
                &mut size,
            );
            if rc != ERROR_SUCCESS {
                return None;
            }
            let wide: Vec<u16> = buf
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
            Some(String::from_utf16_lossy(&wide[..end]))
        }
    }

    pub fn read_turbo_boost() -> Result<(TurboBoostMode, TurboBoostMode), PowerError> {
        let scheme = get_active_scheme_guid()?;
        unsafe {
            let mut ac = 0u32;
            let mut dc = 0u32;
            let rc_ac = PowerReadACValueIndex(
                None,
                Some(&scheme),
                Some(&SUBGROUP_PROCESSOR),
                Some(&SETTING_PERFBOOSTMODE),
                &mut ac,
            );
            if rc_ac != ERROR_SUCCESS {
                return Err(PowerError::Win32 {
                    context: "PowerReadACValueIndex(PERFBOOSTMODE)",
                    code: rc_ac.0,
                });
            }
            let rc_dc = PowerReadDCValueIndex(
                None,
                Some(&scheme),
                Some(&SUBGROUP_PROCESSOR),
                Some(&SETTING_PERFBOOSTMODE),
                &mut dc,
            );
            if rc_dc != ERROR_SUCCESS.0 {
                return Err(PowerError::Win32 {
                    context: "PowerReadDCValueIndex(PERFBOOSTMODE)",
                    code: rc_dc,
                });
            }
            Ok((
                TurboBoostMode::from_windows_index(ac),
                TurboBoostMode::from_windows_index(dc),
            ))
        }
    }

    pub fn write_turbo_boost(mode: TurboBoostMode) -> Result<(), PowerError> {
        let scheme = get_active_scheme_guid()?;
        let idx = mode.to_windows_index();
        unsafe {
            let rc_ac = PowerWriteACValueIndex(
                None,
                &scheme,
                Some(&SUBGROUP_PROCESSOR),
                Some(&SETTING_PERFBOOSTMODE),
                idx,
            );
            if rc_ac != ERROR_SUCCESS {
                return Err(PowerError::Win32 {
                    context: "PowerWriteACValueIndex(PERFBOOSTMODE)",
                    code: rc_ac.0,
                });
            }
            let rc_dc = PowerWriteDCValueIndex(
                None,
                &scheme,
                Some(&SUBGROUP_PROCESSOR),
                Some(&SETTING_PERFBOOSTMODE),
                idx,
            );
            if rc_dc != ERROR_SUCCESS.0 {
                return Err(PowerError::Win32 {
                    context: "PowerWriteDCValueIndex(PERFBOOSTMODE)",
                    code: rc_dc,
                });
            }
            // Re-apply active scheme so Windows immediately commits the updated index.
            let rc_apply = PowerSetActiveScheme(None, Some(&scheme));
            if rc_apply != ERROR_SUCCESS {
                return Err(PowerError::Win32 {
                    context: "PowerSetActiveScheme(commit PERFBOOSTMODE)",
                    code: rc_apply.0,
                });
            }
        }
        Ok(())
    }

    struct DevInfoGuard(HDEVINFO);
    impl Drop for DevInfoGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = SetupDiDestroyDeviceInfoList(self.0);
            }
        }
    }

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    pub fn read_battery() -> Result<BatteryTelemetry, PowerError> {
        let mut sps = SYSTEM_POWER_STATUS::default();
        unsafe {
            GetSystemPowerStatus(&mut sps).map_err(|e| PowerError::Win32 {
                context: "GetSystemPowerStatus",
                code: e.code().0 as u32,
            })?;
        }

        let power_source = match sps.ACLineStatus {
            1 => PowerSource::Ac,
            0 => PowerSource::Battery,
            _ => PowerSource::Unknown,
        };
        let charge_percent = if sps.BatteryLifePercent <= 100 {
            Some(sps.BatteryLifePercent)
        } else {
            None
        };

        let mut telemetry = BatteryTelemetry {
            power_source,
            charge_percent,
            charging: (sps.BatteryFlag & 8) != 0,
            discharging: power_source == PowerSource::Battery,
            design_capacity_mwh: None,
            full_charged_capacity_mwh: None,
            remaining_capacity_mwh: None,
            wear_level_pct: None,
            rate_watts: None,
            voltage_mv: None,
            cycle_count: None,
        };

        // Query detailed capacity, wear level, and instantaneous Watt rate via Battery IOCTL.
        if let Ok(detail) = query_first_battery_ioctl() {
            telemetry.charging = detail.charging;
            telemetry.discharging = detail.discharging;
            telemetry.design_capacity_mwh = detail.design_capacity_mwh;
            telemetry.full_charged_capacity_mwh = detail.full_charged_capacity_mwh;
            telemetry.remaining_capacity_mwh = detail.remaining_capacity_mwh;
            telemetry.wear_level_pct = detail.wear_level_pct;
            telemetry.rate_watts = detail.rate_watts;
            telemetry.voltage_mv = detail.voltage_mv;
            telemetry.cycle_count = detail.cycle_count;
        }

        Ok(telemetry)
    }

    struct BatteryIoctlDetail {
        charging: bool,
        discharging: bool,
        design_capacity_mwh: Option<u32>,
        full_charged_capacity_mwh: Option<u32>,
        remaining_capacity_mwh: Option<u32>,
        wear_level_pct: Option<f32>,
        rate_watts: Option<f32>,
        voltage_mv: Option<u32>,
        cycle_count: Option<u32>,
    }

    #[derive(Clone)]
    struct CachedBatteryStatic {
        fetched_at: Instant,
        is_relative: bool,
        design_capacity_mwh: Option<u32>,
        full_charged_capacity_mwh: Option<u32>,
        wear_level_pct: Option<f32>,
        cycle_count: Option<u32>,
    }

    static CACHED_BATTERY_PATH: Mutex<Option<Vec<u16>>> = Mutex::new(None);
    static CACHED_BATTERY_STATIC: Mutex<Option<CachedBatteryStatic>> = Mutex::new(None);

    unsafe fn discover_battery_device_path() -> Result<Vec<u16>, PowerError> {
        unsafe {
            let hdev = SetupDiGetClassDevsW(
                Some(&GUID_DEVICE_BATTERY),
                None,
                None,
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
            .map_err(|_| PowerError::NoBattery)?;
            let _dev_guard = DevInfoGuard(hdev);

            let mut iface_data = SP_DEVICE_INTERFACE_DATA {
                cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..zeroed()
            };

            SetupDiEnumDeviceInterfaces(
                hdev,
                None,
                &GUID_DEVICE_BATTERY,
                0,
                &mut iface_data,
            )
            .map_err(|_| PowerError::NoBattery)?;

            let mut required_size = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(
                hdev,
                &iface_data,
                None,
                0,
                Some(&mut required_size),
                None,
            );
            if required_size == 0 {
                return Err(PowerError::NoBattery);
            }

            let mut buf = vec![0u8; required_size as usize];
            let detail_ptr = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail_ptr).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;

            SetupDiGetDeviceInterfaceDetailW(
                hdev,
                &iface_data,
                Some(detail_ptr),
                required_size,
                None,
                None,
            )
            .map_err(|e| PowerError::Win32 {
                context: "SetupDiGetDeviceInterfaceDetailW",
                code: e.code().0 as u32,
            })?;

            let start = (*detail_ptr).DevicePath.as_ptr();
            let mut len = 0usize;
            while *start.add(len) != 0 {
                len += 1;
            }
            let mut wide = Vec::with_capacity(len + 1);
            wide.extend_from_slice(std::slice::from_raw_parts(start, len));
            wide.push(0);
            Ok(wide)
        }
    }

    unsafe fn open_cached_battery_handle() -> Result<HandleGuard, PowerError> {
        unsafe {
            if let Some(cached) = CACHED_BATTERY_PATH.lock().ok().and_then(|g| g.clone()) {
                if let Ok(h) = CreateFileW(
                    PCWSTR(cached.as_ptr()),
                    FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    None,
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    None,
                ) {
                    if h != INVALID_HANDLE_VALUE {
                        return Ok(HandleGuard(h));
                    }
                }
                if let Ok(mut g) = CACHED_BATTERY_PATH.lock() {
                    *g = None;
                }
            }

            let wide = discover_battery_device_path()?;
            let handle = CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .map_err(|e| PowerError::Win32 {
                context: "CreateFileW(battery)",
                code: e.code().0 as u32,
            })?;
            if handle == INVALID_HANDLE_VALUE {
                return Err(PowerError::NoBattery);
            }
            if let Ok(mut g) = CACHED_BATTERY_PATH.lock() {
                *g = Some(wide);
            }
            Ok(HandleGuard(handle))
        }
    }

    fn query_first_battery_ioctl() -> Result<BatteryIoctlDetail, PowerError> {
        unsafe {
            let handle_guard = open_cached_battery_handle()?;
            let handle = handle_guard.0;

            // 1. IOCTL_BATTERY_QUERY_TAG
            let wait_timeout: u32 = 0;
            let mut tag: u32 = 0;
            let mut bytes_ret: u32 = 0;
            DeviceIoControl(
                handle,
                IOCTL_BATTERY_QUERY_TAG,
                Some(&wait_timeout as *const u32 as *const c_void),
                size_of::<u32>() as u32,
                Some(&mut tag as *mut u32 as *mut c_void),
                size_of::<u32>() as u32,
                Some(&mut bytes_ret),
                None,
            )
            .map_err(|e| PowerError::Win32 {
                context: "IOCTL_BATTERY_QUERY_TAG",
                code: e.code().0 as u32,
            })?;
            if tag == 0 {
                return Err(PowerError::NoBattery);
            }

            // 2. IOCTL_BATTERY_QUERY_INFORMATION (cached 60s; design/full/cycles barely change)
            let static_info = {
                let fresh = CACHED_BATTERY_STATIC
                    .lock()
                    .ok()
                    .and_then(|g| g.clone())
                    .filter(|c| c.fetched_at.elapsed() < Duration::from_secs(60));
                if let Some(c) = fresh {
                    c
                } else {
                    let bqi = BATTERY_QUERY_INFORMATION {
                        BatteryTag: tag,
                        InformationLevel: BatteryInformation,
                        AtRate: 0,
                    };
                    let mut info: BATTERY_INFORMATION = zeroed();
                    DeviceIoControl(
                        handle,
                        IOCTL_BATTERY_QUERY_INFORMATION,
                        Some(&bqi as *const BATTERY_QUERY_INFORMATION as *const c_void),
                        size_of::<BATTERY_QUERY_INFORMATION>() as u32,
                        Some(&mut info as *mut BATTERY_INFORMATION as *mut c_void),
                        size_of::<BATTERY_INFORMATION>() as u32,
                        Some(&mut bytes_ret),
                        None,
                    )
                    .map_err(|e| PowerError::Win32 {
                        context: "IOCTL_BATTERY_QUERY_INFORMATION",
                        code: e.code().0 as u32,
                    })?;

                    let is_relative = (info.Capabilities & BATTERY_CAPACITY_RELATIVE) != 0;
                    let design = if !is_relative && info.DesignedCapacity > 0 {
                        Some(info.DesignedCapacity)
                    } else {
                        None
                    };
                    let full = if !is_relative && info.FullChargedCapacity > 0 {
                        Some(info.FullChargedCapacity)
                    } else {
                        None
                    };
                    let wear = match (design, full) {
                        (Some(d), Some(f)) => compute_wear_level_pct(d, f),
                        _ => None,
                    };
                    let cycle_count = if info.CycleCount > 0 {
                        Some(info.CycleCount)
                    } else {
                        None
                    };
                    let cached = CachedBatteryStatic {
                        fetched_at: Instant::now(),
                        is_relative,
                        design_capacity_mwh: design,
                        full_charged_capacity_mwh: full,
                        wear_level_pct: wear,
                        cycle_count,
                    };
                    if let Ok(mut g) = CACHED_BATTERY_STATIC.lock() {
                        *g = Some(cached.clone());
                    }
                    cached
                }
            };

            // 3. IOCTL_BATTERY_QUERY_STATUS
            let bws = BATTERY_WAIT_STATUS {
                BatteryTag: tag,
                Timeout: 0,
                PowerState: 0,
                LowCapacity: 0,
                HighCapacity: 0,
            };
            let mut status: BATTERY_STATUS = zeroed();
            DeviceIoControl(
                handle,
                IOCTL_BATTERY_QUERY_STATUS,
                Some(&bws as *const BATTERY_WAIT_STATUS as *const c_void),
                size_of::<BATTERY_WAIT_STATUS>() as u32,
                Some(&mut status as *mut BATTERY_STATUS as *mut c_void),
                size_of::<BATTERY_STATUS>() as u32,
                Some(&mut bytes_ret),
                None,
            )
            .map_err(|e| PowerError::Win32 {
                context: "IOCTL_BATTERY_QUERY_STATUS",
                code: e.code().0 as u32,
            })?;

            let remaining = if !static_info.is_relative && status.Capacity != BATTERY_UNKNOWN_CAPACITY {
                Some(status.Capacity)
            } else {
                None
            };
            let charging = (status.PowerState & BATTERY_CHARGING) != 0;
            let discharging = (status.PowerState & BATTERY_DISCHARGING) != 0;
            let rate_watts = decode_battery_rate_watts(status.Rate, charging, discharging);
            let voltage_mv = if status.Voltage != BATTERY_UNKNOWN_VOLTAGE && status.Voltage > 0 {
                Some(status.Voltage)
            } else {
                None
            };

            let _ = WIN32_ERROR(0);
            Ok(BatteryIoctlDetail {
                charging,
                discharging,
                design_capacity_mwh: static_info.design_capacity_mwh,
                full_charged_capacity_mwh: static_info.full_charged_capacity_mwh,
                remaining_capacity_mwh: remaining,
                wear_level_pct: static_info.wear_level_pct,
                rate_watts,
                voltage_mv,
                cycle_count: static_info.cycle_count,
            })
        }
    }

    #[cfg(test)]
    mod win_tests {
        use super::*;

        #[test]
        fn guid_roundtrip() {
            let src = "381b4222-f694-41f0-9685-ff5bb260df2e";
            let parsed = parse_guid(src).unwrap();
            assert_eq!(format_guid(parsed), src);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wear_level_math() {
        assert_eq!(compute_wear_level_pct(0, 50000), None);
        let wear = compute_wear_level_pct(70000, 63000).unwrap();
        assert!((wear - 10.0).abs() < 0.01);
        assert_eq!(compute_wear_level_pct(70000, 72000).unwrap(), 0.0);
    }

    #[test]
    fn rate_watts_decoding() {
        assert_eq!(decode_battery_rate_watts(i32::MIN, false, true), None);
        assert_eq!(decode_battery_rate_watts(-15500, false, true), Some(-15.5));
        assert_eq!(decode_battery_rate_watts(15500, false, true), Some(-15.5));
        assert_eq!(decode_battery_rate_watts(45000, true, false), Some(45.0));
    }
}
