#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// HP OMEN / telemetry services that conflict with fan/RGB control or add idle overhead.
/// Essential Windows/HP WMI ACPI drivers (`hpqBIntM` / `ACPI\PNP0C14`) are NEVER touched.
pub const MANAGED_HP_SERVICES: &[(&str, &str)] = &[
    ("HPOmenCap", "HP OMEN HSA Service (Primary OGH fan/RGB conflict)"),
    ("HPOmenCommandCenter", "HP OMEN Command Center"),
    ("HPAppHelperCap", "HP App Helper"),
    ("HPDiagsCap", "HP Diagnostics"),
    ("HPSysInfoCap", "HP System Info"),
    ("HPNetworkCap", "HP Network Telemetry"),
    ("HpTouchpointAnalyticsService", "HP Touchpoint Analytics"),
    ("hpatchmon", "HP Patch Monitor"),
    ("shpamsvc", "HP App Management"),
];

pub const SERVICE_START_AUTO: u32 = 2;
pub const SERVICE_START_MANUAL: u32 = 3;
pub const SERVICE_START_DISABLED: u32 = 4;
pub const SERVICE_START_DELAYED_AUTO: u32 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HpServiceStatus {
    pub name: String,
    pub description: String,
    pub running: bool,
    pub start_type: u32,
    pub backed_up: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ServiceBackupMap {
    original_start_types: BTreeMap<String, u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceBatchOutcome {
    pub changed: usize,
    pub failed: usize,
    pub skipped: usize,
}

impl ServiceBatchOutcome {
    pub fn describe(self, verb: &str) -> String {
        if self.failed > 0 {
            format!(
                "{verb} {} service(s), {} failed (Admin required).",
                self.changed, self.failed
            )
        } else if self.changed == 0 {
            "No HP services needed changes.".into()
        } else {
            format!("{verb} {} HP service(s).", self.changed)
        }
    }
}

pub struct HpServiceGuard {
    backup_path: PathBuf,
}

impl HpServiceGuard {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            backup_path: data_dir.join("hp_services_backup.json"),
        }
    }

    pub fn scan(&self) -> Vec<HpServiceStatus> {
        let backup = self.load_backup();
        let mut list = Vec::new();
        for &(name, desc) in MANAGED_HP_SERVICES {
            if let Some((start_type, running)) = query_service(name) {
                list.push(HpServiceStatus {
                    name: name.to_string(),
                    description: desc.to_string(),
                    running,
                    start_type,
                    backed_up: backup.original_start_types.contains_key(name),
                });
            }
        }
        list
    }

    pub fn summary_line(&self) -> String {
        let found = self.scan();
        if found.is_empty() {
            return "No conflicting HP services installed.".into();
        }
        let running = found.iter().filter(|s| s.running).count();
        let enabled = found
            .iter()
            .filter(|s| s.start_type != SERVICE_START_DISABLED)
            .count();
        if running > 0 {
            format!(
                "{} running / {} enabled of {} detected HP services",
                running,
                enabled,
                found.len()
            )
        } else {
            format!("0 running ({} HP services silenced/manual)", found.len())
        }
    }

    /// Stops and disables detected HP services after saving each service's original start type.
    /// Services already Disabled are skipped and never overwritten.
    pub fn stop_and_disable_all(&self) -> ServiceBatchOutcome {
        let mut backup = self.load_backup();
        let mut out = ServiceBatchOutcome {
            changed: 0,
            failed: 0,
            skipped: 0,
        };

        for &(name, _) in MANAGED_HP_SERVICES {
            let Some((start_type, running)) = query_service(name) else {
                continue;
            };
            if start_type == SERVICE_START_DISABLED && !running {
                out.skipped += 1;
                continue;
            }

            // Persist original start type BEFORE touching the service so recovery is guaranteed.
            if !backup.original_start_types.contains_key(name)
                && start_type != SERVICE_START_DISABLED
            {
                backup.original_start_types.insert(name.to_string(), start_type);
                self.save_backup(&backup);
            }

            let stopped_ok = !running || stop_service(name);
            let disabled_ok = set_service_start_type(name, SERVICE_START_DISABLED);
            if disabled_ok && stopped_ok {
                out.changed += 1;
            } else {
                out.failed += 1;
            }
        }
        out
    }

    /// Restores every backed-up HP service to its exact recorded original start type.
    pub fn restore_original_state(&self) -> ServiceBatchOutcome {
        let mut backup = self.load_backup();
        let mut out = ServiceBatchOutcome {
            changed: 0,
            failed: 0,
            skipped: 0,
        };

        let entries: Vec<(String, u32)> = backup
            .original_start_types
            .iter()
            .map(|(k, &v)| (k.clone(), v))
            .collect();

        for (name, orig_start) in entries {
            if query_service(&name).is_none() {
                backup.original_start_types.remove(&name);
                continue;
            }
            if set_service_start_type(&name, orig_start) {
                backup.original_start_types.remove(&name);
                out.changed += 1;
            } else {
                out.failed += 1;
            }
        }
        self.save_backup(&backup);
        out
    }

    fn load_backup(&self) -> ServiceBackupMap {
        fs::read_to_string(&self.backup_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save_backup(&self, map: &ServiceBackupMap) {
        if map.original_start_types.is_empty() {
            let _ = fs::remove_file(&self.backup_path);
            return;
        }
        if let Some(parent) = self.backup_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(map) {
            let tmp = self.backup_path.with_extension("json.tmp");
            if fs::write(&tmp, json).is_ok() {
                let _ = fs::rename(&tmp, &self.backup_path);
            }
        }
    }
}

#[cfg(windows)]
fn query_service(name: &str) -> Option<(u32, bool)> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD,
    };
    use windows::Win32::System::Services::{
        CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_MANAGER_CONNECT,
        SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS,
    };

    // 1. Read Start + DelayedAutostart from HKLM\SYSTEM\CurrentControlSet\Services\<name>
    let subkey = HSTRING::from(format!(r"SYSTEM\CurrentControlSet\Services\{name}"));
    let start_type = unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }
        let read_dw = |val_name: &str| -> Option<u32> {
            let vn = HSTRING::from(val_name);
            let mut ty = REG_DWORD;
            let mut data = 0u32;
            let mut sz = std::mem::size_of::<u32>() as u32;
            if RegQueryValueExW(
                hkey,
                PCWSTR(vn.as_ptr()),
                None,
                Some(&mut ty),
                Some(&mut data as *mut u32 as *mut u8),
                Some(&mut sz),
            )
            .is_ok()
            {
                Some(data)
            } else {
                None
            }
        };
        let start = read_dw("Start");
        let delayed = read_dw("DelayedAutostart").unwrap_or(0);
        let _ = RegCloseKey(hkey);
        let st = start?;
        if st == SERVICE_START_AUTO && delayed == 1 {
            SERVICE_START_DELAYED_AUTO
        } else {
            st
        }
    };

    // 2. Check live running status via Win32 SCM
    let running = unsafe {
        let Ok(scm) = OpenSCManagerW(None, None, SC_MANAGER_CONNECT) else {
            return Some((start_type, false));
        };
        let name_h = HSTRING::from(name);
        let is_running = match OpenServiceW(scm, PCWSTR(name_h.as_ptr()), SERVICE_QUERY_STATUS) {
            Ok(svc) => {
                let mut status = SERVICE_STATUS::default();
                let ok = QueryServiceStatus(svc, &mut status).is_ok();
                let _ = CloseServiceHandle(svc);
                ok && status.dwCurrentState == SERVICE_RUNNING
            }
            Err(_) => false,
        };
        let _ = CloseServiceHandle(scm);
        is_running
    };

    Some((start_type, running))
}

#[cfg(windows)]
fn set_service_start_type(name: &str, start_type: u32) -> bool {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::System::Services::{
        ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, OpenSCManagerW,
        OpenServiceW, SC_MANAGER_CONNECT, SERVICE_AUTO_START, SERVICE_CHANGE_CONFIG,
        SERVICE_CONFIG_DELAYED_AUTO_START_INFO, SERVICE_DELAYED_AUTO_START_INFO,
        SERVICE_DEMAND_START, SERVICE_DISABLED, SERVICE_ERROR, SERVICE_NO_CHANGE,
        SERVICE_START_TYPE,
    };

    let (win_start, delayed) = match start_type {
        SERVICE_START_AUTO => (SERVICE_AUTO_START, Some(false)),
        SERVICE_START_MANUAL => (SERVICE_DEMAND_START, None),
        SERVICE_START_DISABLED => (SERVICE_DISABLED, None),
        SERVICE_START_DELAYED_AUTO => (SERVICE_AUTO_START, Some(true)),
        _ => return false,
    };

    unsafe {
        let Ok(scm) = OpenSCManagerW(None, None, SC_MANAGER_CONNECT) else {
            return false;
        };
        let name_h = HSTRING::from(name);
        let ok = match OpenServiceW(scm, PCWSTR(name_h.as_ptr()), SERVICE_CHANGE_CONFIG) {
            Ok(svc) => {
                let changed = ChangeServiceConfigW(
                    svc,
                    windows::Win32::System::Services::ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
                    SERVICE_START_TYPE(win_start.0),
                    SERVICE_ERROR(SERVICE_NO_CHANGE),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                )
                .is_ok();

                if changed {
                    if let Some(is_delayed) = delayed {
                        let info = SERVICE_DELAYED_AUTO_START_INFO {
                            fDelayedAutostart: is_delayed.into(),
                        };
                        let _ = ChangeServiceConfig2W(
                            svc,
                            SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
                            Some(&info as *const _ as *const std::ffi::c_void),
                        );
                    }
                }
                let _ = CloseServiceHandle(svc);
                changed
            }
            Err(_) => false,
        };
        let _ = CloseServiceHandle(scm);
        ok
    }
}

#[cfg(windows)]
fn stop_service(name: &str) -> bool {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::System::Services::{
        CloseServiceHandle, ControlService, OpenSCManagerW, OpenServiceW, SC_MANAGER_CONNECT,
        SERVICE_CONTROL_STOP, SERVICE_STATUS, SERVICE_STOP,
    };

    unsafe {
        let Ok(scm) = OpenSCManagerW(None, None, SC_MANAGER_CONNECT) else {
            return false;
        };
        let name_h = HSTRING::from(name);
        let ok = match OpenServiceW(scm, PCWSTR(name_h.as_ptr()), SERVICE_STOP) {
            Ok(svc) => {
                let mut status = SERVICE_STATUS::default();
                let res = ControlService(svc, SERVICE_CONTROL_STOP, &mut status).is_ok();
                let _ = CloseServiceHandle(svc);
                res
            }
            Err(_) => false,
        };
        let _ = CloseServiceHandle(scm);
        ok
    }
}

#[cfg(not(windows))]
fn query_service(_name: &str) -> Option<(u32, bool)> {
    None
}
#[cfg(not(windows))]
fn set_service_start_type(_name: &str, _start_type: u32) -> bool {
    false
}
#[cfg(not(windows))]
fn stop_service(_name: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcome_summary_formatting() {
        let ok = ServiceBatchOutcome { changed: 3, failed: 0, skipped: 2 };
        assert_eq!(ok.describe("Stopped"), "Stopped 3 HP service(s).");
        let noop = ServiceBatchOutcome { changed: 0, failed: 0, skipped: 4 };
        assert_eq!(noop.describe("Stopped"), "No HP services needed changes.");
    }
}
