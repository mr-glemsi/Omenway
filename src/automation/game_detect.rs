#![allow(dead_code)]

use crate::config::{AppProfileRule, AutomationConfig, ProfileId};
use std::sync::mpsc::Sender;

/// Transient system overlays & screen-capture utilities (e.g. ShareX, Snipping Tool,
/// Game Bar, Start Menu, UAC). Focusing one of these must NEVER trigger fullscreen
/// game switching AND must NEVER restore/exit an already-active profile.
const TRANSIENT_OVERLAY_EXES: &[&str] = &[
    "omenway.exe",
    "sharex.exe",
    "snippingtool.exe",
    "screenclippinghost.exe",
    "lightshot.exe",
    "greenshot.exe",
    "flameshot.exe",
    "picpick.exe",
    "snagit32.exe",
    "snagiteditor.exe",
    "gyazo.exe",
    "shellexperiencehost.exe",
    "shellhost.exe",
    "searchhost.exe",
    "searchapp.exe",
    "startmenuexperiencehost.exe",
    "textinputhost.exe",
    "lockapp.exe",
    "widgets.exe",
    "consent.exe",
    "gamebar.exe",
    "xboxgamebar.exe",
    "nvidia overlay.exe",
    "nvcontainer.exe",
    "rtss.exe",
    "powertoys.colorpickerui.exe",
    "powertoys.powerlauncher.exe",
    "flow.launcher.exe",
    "windhawk.exe",
    "translucenttb.exe",
    "crossdeviceresume.exe",
];

/// Shell, browser & utility executables excluded from automatic fullscreen-game switching
/// unless explicitly added to the user's manual `.exe` rule list.
const IGNORED_FULLSCREEN_EXES: &[&str] = &[
    "explorer.exe",
    "shellexperiencehost.exe",
    "shellhost.exe",
    "searchhost.exe",
    "searchapp.exe",
    "startmenuexperiencehost.exe",
    "lockapp.exe",
    "applicationframehost.exe",
    "textinputhost.exe",
    "widgets.exe",
    "dwm.exe",
    "taskmgr.exe",
    "omenway.exe",
    "sharex.exe",
    "lightshot.exe",
    "greenshot.exe",
    "flameshot.exe",
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
    "vivaldi.exe",
    "arc.exe",
    "zen.exe",
    "floorp.exe",
    "librewolf.exe",
    "waterfox.exe",
    "vlc.exe",
    "mpv.exe",
    "wmplayer.exe",
    "video.ui.exe",
    "photos.exe",
    "potplayermini64.exe",
    "mpc-hc64.exe",
    "mpc-be64.exe",
    "powerpnt.exe",
    "discord.exe",
    "spotify.exe",
    "code.exe",
    "cursor.exe",
    "steam.exe",
    "steamwebhelper.exe",
    "epicgameslauncher.exe",
    "obs64.exe",
    "nvidia overlay.exe",
    "nvcontainer.exe",
    "mstsc.exe",
    "windowsterminal.exe",
    "wt.exe",
    "powershell.exe",
    "pwsh.exe",
    "cmd.exe",
    "snippingtool.exe",
    "screenclippinghost.exe",
    "wallpaper32.exe",
    "wallpaper64.exe",
    "rainmeter.exe",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForegroundAppEvent {
    pub exe_name: String,
    pub is_fullscreen: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GameDetectDecision {
    NoChange,
    SwitchProfile {
        profile: ProfileId,
        reason: String,
    },
    RestoreProfile(ProfileId),
}

/// Evaluates foreground window changes against manual `.exe` rules and fullscreen game detection.
#[derive(Debug, Default)]
pub struct GameDetectEngine {
    saved_profile: Option<ProfileId>,
    active_override_exe: Option<String>,
}

impl GameDetectEngine {
    /// Call whenever the user manually picks a profile or fan override so leaving a fullscreen
    /// window never reverts the user's explicit choice back to an older saved profile.
    pub fn on_manual_override(&mut self) {
        self.saved_profile = None;
        self.active_override_exe = None;
    }

    pub fn evaluate(
        &mut self,
        event: &ForegroundAppEvent,
        cfg: &AutomationConfig,
        current_profile: ProfileId,
    ) -> GameDetectDecision {
        let exe_lower = event.exe_name.trim().to_ascii_lowercase();
        if exe_lower.is_empty() {
            return GameDetectDecision::NoChange;
        }

        // 0. Transient overlays / capture tools (ShareX, Snipping Tool, Start Menu, UAC, etc.)
        // never alter or cancel the active profile unless explicitly bound via a manual rule.
        let manual_rule = find_matching_rule(&cfg.app_rules, &exe_lower);
        if manual_rule.is_none() && is_transient_overlay_exe(&exe_lower) {
            return GameDetectDecision::NoChange;
        }

        // 1. Manual user `.exe` rules take top priority (works windowed or fullscreen)
        if let Some(rule) = manual_rule {
            if self.active_override_exe.as_deref() == Some(exe_lower.as_str()) {
                return GameDetectDecision::NoChange;
            }
            if self.saved_profile.is_none() {
                self.saved_profile = Some(current_profile);
            }
            self.active_override_exe = Some(exe_lower);
            return GameDetectDecision::SwitchProfile {
                profile: rule.profile,
                reason: format!("Rule: {}", rule.exe_name),
            };
        }

        // 2. Automatic fullscreen DirectX/Vulkan game detection
        if cfg.auto_game_detect && event.is_fullscreen && !is_ignored_fullscreen_exe(&exe_lower) {
            if self.active_override_exe.as_deref() == Some(exe_lower.as_str()) {
                return GameDetectDecision::NoChange;
            }
            if self.saved_profile.is_none() {
                self.saved_profile = Some(current_profile);
            }
            self.active_override_exe = Some(exe_lower);
            return GameDetectDecision::SwitchProfile {
                profile: ProfileId::Performance,
                reason: format!("Fullscreen: {}", event.exe_name),
            };
        }

        // 3. Left game / rule app -> restore pre-game profile
        if self.active_override_exe.is_some() {
            self.active_override_exe = None;
            if let Some(prev) = self.saved_profile.take() {
                return GameDetectDecision::RestoreProfile(prev);
            }
        }

        GameDetectDecision::NoChange
    }
}

fn find_matching_rule<'a>(rules: &'a [AppProfileRule], exe_lower: &str) -> Option<&'a AppProfileRule> {
    rules
        .iter()
        .find(|r| r.enabled && r.exe_name.trim().to_ascii_lowercase() == exe_lower)
}

fn is_ignored_fullscreen_exe(exe_lower: &str) -> bool {
    IGNORED_FULLSCREEN_EXES.contains(&exe_lower)
}

fn is_transient_overlay_exe(exe_lower: &str) -> bool {
    TRANSIENT_OVERLAY_EXES.contains(&exe_lower)
}

/// Spawns a zero-polling `SetWinEventHook(EVENT_SYSTEM_FOREGROUND)` watcher thread.
pub fn spawn_foreground_watcher(tx: Sender<ForegroundAppEvent>) -> Result<(), String> {
    #[cfg(windows)]
    {
        win_hook::spawn(tx)
    }
    #[cfg(not(windows))]
    {
        let _ = tx;
        Ok(())
    }
}

#[cfg(windows)]
mod win_hook {
    use super::ForegroundAppEvent;
    use std::mem::size_of;
    use std::sync::mpsc::Sender;
    use std::sync::Mutex;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetClassNameW, GetMessageW, GetWindowLongW, GetWindowRect,
        GetWindowThreadProcessId, IsWindowVisible, TranslateMessage, EVENT_SYSTEM_FOREGROUND,
        GWL_EXSTYLE, GWL_STYLE, MSG, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WS_CAPTION,
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_THICKFRAME,
    };

    static FG_TX: Mutex<Option<Sender<ForegroundAppEvent>>> = Mutex::new(None);

    pub fn spawn(tx: Sender<ForegroundAppEvent>) -> Result<(), String> {
        if let Ok(mut g) = FG_TX.lock() {
            *g = Some(tx);
        }
        std::thread::Builder::new()
            .name("omenway-game-detect".into())
            .spawn(move || unsafe {
                let hook = SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_FOREGROUND,
                    None,
                    Some(win_event_proc),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                );
                if hook.is_invalid() {
                    return;
                }
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let _ = UnhookWinEvent(hook);
            })
            .map_err(|e| format!("spawn game-detect thread: {e}"))?;
        Ok(())
    }

    unsafe extern "system" fn win_event_proc(
        _hook: HWINEVENTHOOK,
        _event: u32,
        hwnd: HWND,
        _id_object: i32,
        _id_child: i32,
        _thread: u32,
        _time: u32,
    ) {
        if hwnd.0.is_null() {
            return;
        }
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                return;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 {
                return;
            }
            let Some(exe_name) = pid_to_exe(pid) else {
                return;
            };
            let is_fullscreen = window_is_fullscreen(hwnd);
            if let Ok(g) = FG_TX.lock() {
                if let Some(ref tx) = *g {
                    let _ = tx.send(ForegroundAppEvent {
                        exe_name,
                        is_fullscreen,
                    });
                }
            }
        }
    }

    unsafe fn pid_to_exe(pid: u32) -> Option<String> {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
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
            let path = String::from_utf16_lossy(&buf[..len as usize]);
            path.rsplit('\\').next().map(ToString::to_string)
        }
    }

    unsafe fn window_is_fullscreen(hwnd: HWND) -> bool {
        unsafe {
            // Exclude desktop / shell / taskbar host window classes that span the monitor
            let mut cls_buf = [0u16; 64];
            let cls_len = GetClassNameW(hwnd, &mut cls_buf) as usize;
            if cls_len > 0 {
                let cls = String::from_utf16_lossy(&cls_buf[..cls_len]);
                if matches!(
                    cls.as_str(),
                    "Progman"
                        | "WorkerW"
                        | "Shell_TrayWnd"
                        | "Shell_SecondaryTrayWnd"
                        | "NotifyIconOverflowWindow"
                        | "Windows.UI.Core.CoreWindow"
                ) {
                    return false;
                }
            }

            // Screen-capture overlays, tool windows, and layered HUDs are never fullscreen games.
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if (ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_LAYERED.0 | WS_EX_NOACTIVATE.0)) != 0 {
                return false;
            }

            // Standard overlapped windows with titlebar + resize border (e.g. maximized with auto-hide taskbar)
            // are not true borderless/exclusive fullscreen games.
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            if (style & WS_CAPTION.0) == WS_CAPTION.0 && (style & WS_THICKFRAME.0) != 0 {
                return false;
            }

            let mut win_rect = RECT::default();
            if GetWindowRect(hwnd, &mut win_rect).is_err() {
                return false;
            }
            let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            if hmon.is_invalid() {
                return false;
            }
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
                return false;
            }
            let mr = mi.rcMonitor;
            let w = win_rect.right - win_rect.left;
            let h = win_rect.bottom - win_rect.top;
            let mw = mr.right - mr.left;
            let mh = mr.bottom - mr.top;
            w >= mw && h >= mh && win_rect.left <= mr.left && win_rect.top <= mr.top
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_game_switches_and_restores_on_exit() {
        let cfg = AutomationConfig::default();
        let mut engine = GameDetectEngine::default();

        // Browser fullscreen is ignored
        let browser = ForegroundAppEvent {
            exe_name: "chrome.exe".into(),
            is_fullscreen: true,
        };
        assert_eq!(
            engine.evaluate(&browser, &cfg, ProfileId::Balanced),
            GameDetectDecision::NoChange
        );

        // Fullscreen game switches to Performance
        let game = ForegroundAppEvent {
            exe_name: "Cyberpunk2077.exe".into(),
            is_fullscreen: true,
        };
        assert!(matches!(
            engine.evaluate(&game, &cfg, ProfileId::Balanced),
            GameDetectDecision::SwitchProfile {
                profile: ProfileId::Performance,
                ..
            }
        ));

        // Returning to desktop / non-game restores Balanced
        let desktop = ForegroundAppEvent {
            exe_name: "notepad.exe".into(),
            is_fullscreen: false,
        };
        assert_eq!(
            engine.evaluate(&desktop, &cfg, ProfileId::Performance),
            GameDetectDecision::RestoreProfile(ProfileId::Balanced)
        );
    }

    #[test]
    fn manual_exe_rule_overrides_windowed_app() {
        let mut cfg = AutomationConfig::default();
        cfg.app_rules.push(AppProfileRule {
            exe_name: "blender.exe".into(),
            profile: ProfileId::Custom,
            enabled: true,
        });
        let mut engine = GameDetectEngine::default();
        let ev = ForegroundAppEvent {
            exe_name: "Blender.exe".into(),
            is_fullscreen: false,
        };
        assert!(matches!(
            engine.evaluate(&ev, &cfg, ProfileId::Silent),
            GameDetectDecision::SwitchProfile {
                profile: ProfileId::Custom,
                ..
            }
        ));
    }

    #[test]
    fn manual_override_prevents_game_exit_from_reverting_profile() {
        let cfg = AutomationConfig::default();
        let mut engine = GameDetectEngine::default();

        let game = ForegroundAppEvent {
            exe_name: "RustClient.exe".into(),
            is_fullscreen: true,
        };
        assert!(matches!(
            engine.evaluate(&game, &cfg, ProfileId::Balanced),
            GameDetectDecision::SwitchProfile {
                profile: ProfileId::Performance,
                ..
            }
        ));

        // User manually chooses Custom while game was active
        engine.on_manual_override();

        // Alt-tabbing out must NOT revert back to Balanced
        let desktop = ForegroundAppEvent {
            exe_name: "notepad.exe".into(),
            is_fullscreen: false,
        };
        assert_eq!(
            engine.evaluate(&desktop, &cfg, ProfileId::Custom),
            GameDetectDecision::NoChange
        );
    }

    #[test]
    fn sharex_capture_overlay_never_switches_or_restores_profile() {
        let cfg = AutomationConfig::default();
        let mut engine = GameDetectEngine::default();

        // 1. Taking a ShareX screenshot on desktop (Silent mode) must do nothing
        let sharex = ForegroundAppEvent {
            exe_name: "ShareX.exe".into(),
            is_fullscreen: true,
        };
        assert_eq!(
            engine.evaluate(&sharex, &cfg, ProfileId::Silent),
            GameDetectDecision::NoChange
        );

        // 2. Taking a ShareX screenshot while inside a fullscreen game must NOT restore Balanced
        let game = ForegroundAppEvent {
            exe_name: "RustClient.exe".into(),
            is_fullscreen: true,
        };
        assert!(matches!(
            engine.evaluate(&game, &cfg, ProfileId::Balanced),
            GameDetectDecision::SwitchProfile {
                profile: ProfileId::Performance,
                ..
            }
        ));
        assert_eq!(
            engine.evaluate(&sharex, &cfg, ProfileId::Performance),
            GameDetectDecision::NoChange
        );
    }
}
