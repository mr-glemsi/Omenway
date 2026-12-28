#![allow(dead_code)]

use crate::config::StorageMode;
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use thiserror::Error;

pub const GITHUB_REPO_OWNER: &str = "mr-glemsi";
pub const GITHUB_REPO_NAME: &str = "Omenway";
pub const STARTUP_TASK_NAME: &str = "Omenway";

#[derive(Debug, Error)]
pub enum UpdaterError {
    #[error("HTTP request failed: {0}")]
    Http(String),
    #[error("JSON parse failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("No matching release asset found for this distribution mode")]
    NoMatchingAsset,
    #[error("Downloaded binary failed basic PE signature check")]
    InvalidExecutable,
    #[error("Unsupported platform")]
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub tag_name: String,
    pub version: (u32, u32, u32),
    pub html_url: String,
    pub installer_asset: Option<ReleaseAsset>,
    pub portable_asset: Option<ReleaseAsset>,
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// Parses `"v0.2.1"`, `"0.2.1"`, or `"0.2.1-beta.1"` into `(major, minor, patch)`.
pub fn parse_semver(tag: &str) -> Option<(u32, u32, u32)> {
    let clean = tag.trim().trim_start_matches(['v', 'V']);
    let core = clean.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    Some((major, minor, patch))
}

pub fn current_version() -> (u32, u32, u32) {
    parse_semver(env!("CARGO_PKG_VERSION")).unwrap_or((0, 1, 0))
}

pub fn is_newer_version(current: (u32, u32, u32), candidate: (u32, u32, u32)) -> bool {
    candidate > current
}

/// Selects the appropriate release assets for Installed (Inno Setup) and Portable modes.
pub fn parse_release_json(json_str: &str) -> Result<Option<UpdateInfo>, UpdaterError> {
    let rel: GhRelease = serde_json::from_str(json_str)?;
    let Some(ver) = parse_semver(&rel.tag_name) else {
        return Ok(None);
    };
    if !is_newer_version(current_version(), ver) {
        return Ok(None);
    }

    let mut installer_asset = None;
    let mut portable_asset = None;
    for a in rel.assets {
        let lower = a.name.to_ascii_lowercase();
        let asset = ReleaseAsset {
            name: a.name,
            download_url: a.browser_download_url,
            size: a.size,
        };
        if lower.ends_with(".exe") && (lower.contains("setup") || lower.contains("installer")) {
            installer_asset = Some(asset);
        } else if lower == "omenway.exe"
            || (lower.ends_with(".exe") && lower.contains("portable"))
        {
            portable_asset = Some(asset);
        }
    }

    Ok(Some(UpdateInfo {
        tag_name: rel.tag_name,
        version: ver,
        html_url: rel.html_url,
        installer_asset,
        portable_asset,
    }))
}

/// Queries GitHub Releases API (`mr-glemsi/Omenway/releases/latest`) via native Windows WinHTTP.
pub fn check_latest_release() -> Result<Option<UpdateInfo>, UpdaterError> {
    let url = format!(
        "https://api.github.com/repos/{GITHUB_REPO_OWNER}/{GITHUB_REPO_NAME}/releases/latest"
    );
    let body = http_get_bytes(&url)?;
    let text = String::from_utf8(body)
        .map_err(|e| UpdaterError::Http(format!("UTF-8 decode error: {e}")))?;
    parse_release_json(&text)
}

/// Downloads and applies an update silently:
/// - Installed (`AppData`): downloads Inno Setup installer and launches with `/SILENT /CLOSEAPPLICATIONS /RESTARTAPPLICATIONS`.
/// - Portable: downloads new `.exe`, verifies PE `"MZ"` header, atomically renames running `.exe` to `.old` and swaps in new `.exe`, then launches it.
/// Returns `Ok(true)` when the caller should exit immediately so the update finishes.
pub fn download_and_install_update(
    info: &UpdateInfo,
    mode: StorageMode,
) -> Result<bool, UpdaterError> {
    match mode {
        StorageMode::AppData => {
            let asset = info
                .installer_asset
                .as_ref()
                .ok_or(UpdaterError::NoMatchingAsset)?;
            let bytes = http_get_bytes(&asset.download_url)?;
            verify_pe_header(&bytes)?;

            let tmp_installer = std::env::temp_dir().join(&asset.name);
            fs::write(&tmp_installer, &bytes)?;

            Command::new(&tmp_installer)
                .args([
                    "/SILENT",
                    "/CLOSEAPPLICATIONS",
                    "/RESTARTAPPLICATIONS",
                ])
                .spawn()?;
            Ok(true)
        }
        StorageMode::Portable => {
            let asset = info
                .portable_asset
                .as_ref()
                .ok_or(UpdaterError::NoMatchingAsset)?;
            let bytes = http_get_bytes(&asset.download_url)?;
            verify_pe_header(&bytes)?;

            let current_exe = std::env::current_exe()?;
            let new_exe = current_exe.with_extension("new.exe");
            let old_exe = current_exe.with_extension("old.exe");

            fs::write(&new_exe, &bytes)?;
            let _ = fs::remove_file(&old_exe);

            // Windows permits renaming a currently running executable;
            // swap in the new binary atomically without needing a .bat script.
            fs::rename(&current_exe, &old_exe)?;
            if let Err(e) = fs::rename(&new_exe, &current_exe) {
                let _ = fs::rename(&old_exe, &current_exe);
                return Err(UpdaterError::Io(e));
            }

            Command::new(&current_exe).spawn()?;
            Ok(true)
        }
    }
}

/// Cleans up leftover `omenway.old.exe` after a successful portable self-update.
pub fn cleanup_old_portable_binary() {
    if let Ok(exe) = std::env::current_exe() {
        let old = exe.with_extension("old.exe");
        if old.exists() {
            let _ = fs::remove_file(old);
        }
    }
}

fn verify_pe_header(bytes: &[u8]) -> Result<(), UpdaterError> {
    if bytes.len() < 64 || &bytes[0..2] != b"MZ" {
        return Err(UpdaterError::InvalidExecutable);
    }
    Ok(())
}

// ── Task Scheduler Elevated Startup (UAC-Free OnLogon) ───────────────────────

/// Generates a Windows Task Scheduler XML definition with:
/// - `RunLevel = HighestAvailable` (UAC-free Admin startup for WMI hardware control)
/// - `DisallowStartIfOnBatteries = false` & `StopIfGoingOnBatteries = false` (laptop safe!)
/// - `ExecutionTimeLimit = PT0S` (never killed after 72h)
pub fn build_startup_task_xml(exe_path: &Path) -> String {
    let escaped = xml_escape(&exe_path.display().to_string());
    let work_dir = exe_path
        .parent()
        .map(|p| xml_escape(&p.display().to_string()))
        .unwrap_or_default();

    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Omenway - Lightweight, driverless HP Omen / Victus control utility (requires Administrator privileges for HP BIOS WMI control)</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>false</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{escaped}</Command>
      <WorkingDirectory>{work_dir}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub fn is_startup_task_registered() -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("schtasks.exe")
            .args(["/Query", "/TN", STARTUP_TASK_NAME])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn set_startup_task(enabled: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        if !enabled {
            let out = Command::new("schtasks.exe")
                .args(["/Delete", "/TN", STARTUP_TASK_NAME, "/F"])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .map_err(|e| format!("schtasks delete failed: {e}"))?;
            if out.status.success() || !is_startup_task_registered() {
                return Ok(());
            }
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }

        let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        let xml = build_startup_task_xml(&exe);
        let xml_path: PathBuf = std::env::temp_dir().join("omenway_startup_task.xml");
        // Write UTF-16LE with BOM as required by Task Scheduler XML schema
        let mut utf16_bytes = Vec::with_capacity(2 + xml.len() * 2);
        utf16_bytes.extend_from_slice(&[0xFF, 0xFE]);
        for u in xml.encode_utf16() {
            utf16_bytes.extend_from_slice(&u.to_le_bytes());
        }
        fs::write(&xml_path, &utf16_bytes).map_err(|e| format!("write task XML: {e}"))?;

        let out = Command::new("schtasks.exe")
            .args([
                "/Create",
                "/TN",
                STARTUP_TASK_NAME,
                "/XML",
                &xml_path.display().to_string(),
                "/F",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("schtasks create failed: {e}"))?;
        let _ = fs::remove_file(&xml_path);

        if out.status.success() {
            Ok(())
        } else {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let out_s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            Err(if err.is_empty() { out_s } else { err })
        }
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Err("Windows only".into())
    }
}

// ── Native Windows WinHTTP HTTPS Client (Zero Extra Crates) ──────────────────

fn http_get_bytes(url: &str) -> Result<Vec<u8>, UpdaterError> {
    #[cfg(windows)]
    {
        win_http::get_bytes(url)
    }
    #[cfg(not(windows))]
    {
        let _ = url;
        Err(UpdaterError::Unsupported)
    }
}

#[cfg(windows)]
mod win_http {
    use super::UpdaterError;
    use std::ffi::c_void;
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Networking::WinHttp::{
        WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
        WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
        WinHttpSendRequest, URL_COMPONENTS, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        WINHTTP_FLAG_SECURE, WINHTTP_INTERNET_SCHEME, WINHTTP_OPEN_REQUEST_FLAGS,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    };

    struct HInternetGuard(*mut c_void);
    impl Drop for HInternetGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    pub fn get_bytes(url: &str) -> Result<Vec<u8>, UpdaterError> {
        let url_h = HSTRING::from(url);
        let mut host_buf = [0u16; 256];
        let mut path_buf = [0u16; 2048];
        let mut comps = URL_COMPONENTS {
            dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
            lpszHostName: windows::core::PWSTR(host_buf.as_mut_ptr()),
            dwHostNameLength: host_buf.len() as u32,
            lpszUrlPath: windows::core::PWSTR(path_buf.as_mut_ptr()),
            dwUrlPathLength: path_buf.len() as u32,
            ..Default::default()
        };

        unsafe {
            WinHttpCrackUrl(url_h.as_wide(), 0, &mut comps)
                .map_err(|e| UpdaterError::Http(format!("WinHttpCrackUrl: {e}")))?;

            let host = String::from_utf16_lossy(&host_buf[..comps.dwHostNameLength as usize]);
            let path = String::from_utf16_lossy(&path_buf[..comps.dwUrlPathLength as usize]);
            let port = comps.nPort;
            let is_https = comps.nScheme == WINHTTP_INTERNET_SCHEME(2);

            let ua = HSTRING::from(format!("Omenway/{}", env!("CARGO_PKG_VERSION")));
            let session = WinHttpOpen(
                PCWSTR(ua.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            );
            if session.is_null() {
                return Err(UpdaterError::Http("WinHttpOpen failed".into()));
            }
            let _session_guard = HInternetGuard(session);

            let host_h = HSTRING::from(&host);
            let conn = WinHttpConnect(session, PCWSTR(host_h.as_ptr()), port, 0);
            if conn.is_null() {
                return Err(UpdaterError::Http("WinHttpConnect failed".into()));
            }
            let _conn_guard = HInternetGuard(conn);

            let verb_h = HSTRING::from("GET");
            let path_h = HSTRING::from(&path);
            let flags = if is_https {
                WINHTTP_FLAG_SECURE
            } else {
                WINHTTP_OPEN_REQUEST_FLAGS(0)
            };
            let req = WinHttpOpenRequest(
                conn,
                PCWSTR(verb_h.as_ptr()),
                PCWSTR(path_h.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            );
            if req.is_null() {
                return Err(UpdaterError::Http("WinHttpOpenRequest failed".into()));
            }
            let _req_guard = HInternetGuard(req);

            let headers = HSTRING::from("Accept: application/vnd.github+json\r\n");
            WinHttpSendRequest(req, Some(headers.as_wide()), None, 0, 0, 0)
                .map_err(|e| UpdaterError::Http(format!("WinHttpSendRequest: {e}")))?;
            WinHttpReceiveResponse(req, std::ptr::null_mut())
                .map_err(|e| UpdaterError::Http(format!("WinHttpReceiveResponse: {e}")))?;

            let mut status_code: u32 = 0;
            let mut status_len = std::mem::size_of::<u32>() as u32;
            WinHttpQueryHeaders(
                req,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut status_code as *mut u32 as *mut c_void),
                &mut status_len,
                std::ptr::null_mut(),
            )
            .map_err(|e| UpdaterError::Http(format!("WinHttpQueryHeaders: {e}")))?;

            if status_code != 200 {
                return Err(UpdaterError::Http(format!("HTTP {status_code}")));
            }

            let mut result = Vec::new();
            loop {
                let mut avail: u32 = 0;
                WinHttpQueryDataAvailable(req, &mut avail)
                    .map_err(|e| UpdaterError::Http(format!("WinHttpQueryDataAvailable: {e}")))?;
                if avail == 0 {
                    break;
                }
                let mut chunk = vec![0u8; avail as usize];
                let mut read: u32 = 0;
                WinHttpReadData(req, chunk.as_mut_ptr() as *mut c_void, avail, &mut read)
                    .map_err(|e| UpdaterError::Http(format!("WinHttpReadData: {e}")))?;
                if read == 0 {
                    break;
                }
                result.extend_from_slice(&chunk[..read as usize]);
                // Cap download at 64 MB for safety
                if result.len() > 64 * 1024 * 1024 {
                    return Err(UpdaterError::Http("Response exceeded 64 MB safety cap".into()));
                }
            }
            Ok(result)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_and_comparison() {
        assert_eq!(parse_semver("v0.2.5"), Some((0, 2, 5)));
        assert_eq!(parse_semver("1.4.0-rc.1"), Some((1, 4, 0)));
        assert_eq!(parse_semver("invalid"), None);
        assert!(is_newer_version((0, 1, 0), (0, 2, 0)));
        assert!(!is_newer_version((0, 2, 0), (0, 2, 0)));
        assert!(!is_newer_version((0, 2, 0), (0, 1, 9)));
    }

    #[test]
    fn parse_github_release_selects_installer_and_portable_assets() {
        let sample = r#"{
            "tag_name": "v9.9.9",
            "html_url": "https://github.com/mr-glemsi/Omenway/releases/tag/v9.9.9",
            "assets": [
                {
                    "name": "Omenway-Setup-9.9.9.exe",
                    "browser_download_url": "https://example.com/setup.exe",
                    "size": 12000000
                },
                {
                    "name": "omenway.exe",
                    "browser_download_url": "https://example.com/omenway.exe",
                    "size": 10400000
                }
            ]
        }"#;
        let info = parse_release_json(sample).unwrap().unwrap();
        assert_eq!(info.version, (9, 9, 9));
        assert_eq!(
            info.installer_asset.as_ref().unwrap().name,
            "Omenway-Setup-9.9.9.exe"
        );
        assert_eq!(info.portable_asset.as_ref().unwrap().name, "omenway.exe");
    }

    #[test]
    fn startup_task_xml_escapes_path_and_allows_battery() {
        let xml = build_startup_task_xml(Path::new(r"C:\Program Files\Omenway & Tools\omenway.exe"));
        assert!(xml.contains("Omenway &amp; Tools"));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
    }
}
