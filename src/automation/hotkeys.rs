#![allow(dead_code)]

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::Sender;
use std::time::{SystemTime, UNIX_EPOCH};

/// Actions triggered by OMEN hardware key or Win32 global hotkeys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    OmenKeyPressed,
    CycleProfile,
    ToggleMaxFan,
    ToggleRefreshRate,
}

const OMEN_KEY_DEBOUNCE_MS: i64 = 300;
static LAST_OMEN_KEY_MS: AtomicI64 = AtomicI64::new(0);
static OMEN_KEY_ENABLED: AtomicBool = AtomicBool::new(true);

pub fn set_omen_key_enabled(enabled: bool) {
    OMEN_KEY_ENABLED.store(enabled, Ordering::Relaxed);
}

/// Shared debounce guard between the `WH_KEYBOARD_LL` hook and `hpqBEvnt` WMI watcher.
pub fn try_claim_omen_key_press(now_ms: i64) -> bool {
    let prev = LAST_OMEN_KEY_MS.load(Ordering::Relaxed);
    if now_ms - prev < OMEN_KEY_DEBOUNCE_MS {
        return false;
    }
    LAST_OMEN_KEY_MS
        .compare_exchange(prev, now_ms, Ordering::SeqCst, Ordering::Relaxed)
        .is_ok()
}

fn current_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Pure classifier for `WH_KEYBOARD_LL` candidates matching OmenCore's strict allow/deny rules.
/// Never intercepts brightness keys (F1/F2/F3), F11, ScrollLock, Pause, NumLock, PrintScreen, or Calculator.
pub fn is_omen_keyboard_candidate(vk_code: u32, scan_code: u32) -> bool {
    // Explicit NEVER-INTERCEPT keys (prevent hijacking brightness, PrintScreen, ScrollLock, Calculator)
    const NEVER_INTERCEPT_VKS: &[u32] = &[
        0x70, // F1 (brightness down)
        0x71, // F2 (brightness up)
        0x72, // F3
        0x7A, // F11
        0x91, // Scroll Lock (scan 0x46 conflicts with OMEN)
        0x13, // Pause/Break
        0x90, // Num Lock
        0x2C, // Print Screen
    ];
    if NEVER_INTERCEPT_VKS.contains(&vk_code) || scan_code == 0x0021 {
        return false;
    }

    match vk_code {
        0x9D => true,                   // VK_OMEN_157
        0x87 => true,                   // VK_F24 (used by some OMEN models)
        0xB7 => scan_code == 0xE045,    // VK_LAUNCH_APP2 ONLY with OMEN scan code 0xE045
        _ => false,
    }
}

/// Client-side fail-closed filter for unfiltered `SELECT * FROM hpqBEvnt` WMI events.
pub fn classify_hp_wmi_event(event_id: i32, event_data: i32) -> Option<HotkeyAction> {
    if event_id != 29 {
        return None;
    }
    match event_data {
        8613 => Some(HotkeyAction::OmenKeyPressed),
        8614 => Some(HotkeyAction::CycleProfile),
        _ => None,
    }
}

/// Spawns the global hotkey + OMEN hardware key listeners (WMI `hpqBEvnt` + `WH_KEYBOARD_LL`).
pub fn spawn_hotkey_and_omen_listeners(tx: Sender<HotkeyAction>) -> Result<(), String> {
    #[cfg(windows)]
    {
        win_hotkeys::spawn(tx)
    }
    #[cfg(not(windows))]
    {
        let _ = tx;
        Ok(())
    }
}

/// Displays a sleek, ~1.5s, click-through, non-focus-stealing HUD pill in the top-right corner.
/// Safe over fullscreen games (never triggers Alt-Tab; destroyed immediately after fade-out).
pub fn show_clickthrough_osd(title: &str, subtitle: &str) {
    #[cfg(windows)]
    {
        win_osd::show(title.to_string(), subtitle.to_string());
    }
    #[cfg(not(windows))]
    {
        let _ = (title, subtitle);
    }
}

#[cfg(windows)]
mod win_hotkeys {
    use super::{
        classify_hp_wmi_event, current_epoch_ms, is_omen_keyboard_candidate,
        try_claim_omen_key_press, HotkeyAction, OMEN_KEY_ENABLED,
    };
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::Sender;
    use std::sync::Mutex;
    use windows::core::{BSTR, HSTRING, PCWSTR, VARIANT};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RPC_E_CHANGED_MODE, WPARAM};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Wmi::{
        IWbemClassObject, IWbemLocator, WbemLocator, WBEM_FLAG_FORWARD_ONLY,
        WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_INFINITE,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, VK_F10, VK_F11,
        VK_F9,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetMessageW, GetSystemMetrics, SetWindowsHookExW,
        TranslateMessage, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, MSG, SM_REMOTESESSION,
        WH_KEYBOARD_LL, WM_HOTKEY, WM_KEYDOWN, WM_SYSKEYDOWN,
    };

    const HK_CYCLE_PROFILE: i32 = 1;
    const HK_TOGGLE_MAX_FAN: i32 = 2;
    const HK_TOGGLE_HZ: i32 = 3;
    const RPC_C_AUTHN_WINNT: u32 = 10;
    const RPC_C_AUTHZ_NONE: u32 = 0;

    static HK_TX: Mutex<Option<Sender<HotkeyAction>>> = Mutex::new(None);
    static LL_HOOK: Mutex<isize> = Mutex::new(0);

    pub fn spawn(tx: Sender<HotkeyAction>) -> Result<(), String> {
        if let Ok(mut g) = HK_TX.lock() {
            *g = Some(tx.clone());
        }

        // Thread 1: Win32 Global Hotkeys + WH_KEYBOARD_LL hook (blocking GetMessageW)
        std::thread::Builder::new()
            .name("omenway-hotkeys".into())
            .spawn(move || unsafe {
                let hmod = GetModuleHandleW(None).unwrap_or_default();
                if let Ok(hhook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_kbd_proc), hmod, 0) {
                    if let Ok(mut g) = LL_HOOK.lock() {
                        *g = hhook.0 as isize;
                    }
                }

                // Register default global shortcuts: Ctrl+Alt+F9/F10/F11
                let mods = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
                let _ = RegisterHotKey(HWND::default(), HK_CYCLE_PROFILE, mods, u32::from(VK_F9.0));
                let _ = RegisterHotKey(HWND::default(), HK_TOGGLE_MAX_FAN, mods, u32::from(VK_F10.0));
                let _ = RegisterHotKey(HWND::default(), HK_TOGGLE_HZ, mods, u32::from(VK_F11.0));

                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    if msg.message == WM_HOTKEY {
                        match msg.wParam.0 as i32 {
                            HK_CYCLE_PROFILE => emit(HotkeyAction::CycleProfile),
                            HK_TOGGLE_MAX_FAN => emit(HotkeyAction::ToggleMaxFan),
                            HK_TOGGLE_HZ => emit(HotkeyAction::ToggleRefreshRate),
                            _ => {}
                        }
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                let _ = UnregisterHotKey(HWND::default(), HK_CYCLE_PROFILE);
                let _ = UnregisterHotKey(HWND::default(), HK_TOGGLE_MAX_FAN);
                let _ = UnregisterHotKey(HWND::default(), HK_TOGGLE_HZ);
                if let Ok(mut g) = LL_HOOK.lock() {
                    if *g != 0 {
                        let _ = UnhookWindowsHookEx(HHOOK(*g as *mut _));
                        *g = 0;
                    }
                }
            })
            .map_err(|e| format!("spawn hotkey thread: {e}"))?;

        // Thread 2: Unfiltered WMI hpqBEvnt watcher (essential on Victus/OMEN models where
        // the OMEN key never emits a keyboard VK/scan code and WQL WHERE silently fails).
        let _ = std::thread::Builder::new()
            .name("omenway-hpqbevnt".into())
            .spawn(move || {
                run_wmi_event_loop(tx);
            });

        Ok(())
    }

    fn emit(action: HotkeyAction) {
        if let Ok(g) = HK_TX.lock() {
            if let Some(ref tx) = *g {
                let _ = tx.send(action);
            }
        }
    }

    unsafe extern "system" fn ll_kbd_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            if code >= 0
                && OMEN_KEY_ENABLED.load(Ordering::Relaxed)
                && GetSystemMetrics(SM_REMOTESESSION) == 0
            {
                let msg = wparam.0 as u32;
                if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                    let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
                    if is_omen_keyboard_candidate(kb.vkCode, kb.scanCode) {
                        if try_claim_omen_key_press(current_epoch_ms()) {
                            emit(HotkeyAction::OmenKeyPressed);
                        }
                        // Swallow the key so HP OMEN Gaming Hub isn't launched.
                        return LRESULT(1);
                    }
                }
            }
            CallNextHookEx(HHOOK::default(), code, wparam, lparam)
        }
    }

    fn run_wmi_event_loop(tx: Sender<HotkeyAction>) {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            if hr.is_err() && hr != RPC_E_CHANGED_MODE {
                return;
            }
            let Ok(locator) = CoCreateInstance::<_, IWbemLocator>(
                &WbemLocator,
                None,
                CLSCTX_INPROC_SERVER,
            ) else {
                return;
            };
            let Ok(services) = locator.ConnectServer(
                &BSTR::from(r"root\wmi"),
                &BSTR::new(),
                &BSTR::new(),
                &BSTR::new(),
                0,
                &BSTR::new(),
                None,
            ) else {
                return;
            };
            let _ = CoSetProxyBlanket(
                &services,
                RPC_C_AUTHN_WINNT,
                RPC_C_AUTHZ_NONE,
                None,
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            );

            // Unfiltered subscription — client-side fail-closed filtering below.
            let Ok(enumerator) = services.ExecNotificationQuery(
                &BSTR::from("WQL"),
                &BSTR::from("SELECT * FROM hpqBEvnt"),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            ) else {
                return;
            };

            loop {
                let mut objs = [None; 1];
                let mut returned = 0u32;
                let hr = enumerator.Next(WBEM_INFINITE, &mut objs, &mut returned);
                if hr.is_err() || returned == 0 {
                    break;
                }
                if !OMEN_KEY_ENABLED.load(Ordering::Relaxed)
                    || GetSystemMetrics(SM_REMOTESESSION) != 0
                {
                    continue;
                }
                if let Some(obj) = &objs[0] {
                    let event_id = read_wmi_i32(obj, "eventId");
                    let event_data = read_wmi_i32(obj, "eventData");
                    if let (Some(id), Some(data)) = (event_id, event_data) {
                        if let Some(action) = classify_hp_wmi_event(id, data) {
                            if try_claim_omen_key_press(current_epoch_ms()) {
                                let _ = tx.send(action);
                            }
                        }
                    }
                }
            }
        }
    }

    unsafe fn read_wmi_i32(obj: &IWbemClassObject, prop: &str) -> Option<i32> {
        let mut var = VARIANT::new();
        let name = HSTRING::from(prop);
        unsafe {
            obj.Get(PCWSTR(name.as_ptr()), 0, &mut var, None, None).ok()?;
        }
        i32::try_from(&var)
            .ok()
            .or_else(|| u32::try_from(&var).ok().map(|v| v as i32))
            .or_else(|| u16::try_from(&var).ok().map(i32::from))
    }
}

#[cfg(windows)]
mod win_osd {
    use std::mem::zeroed;
    use std::sync::Mutex;
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
        RoundRect, SelectObject, SetBkMode, SetTextColor, DT_CENTER, DT_SINGLELINE, DT_VCENTER,
        PAINTSTRUCT, PS_SOLID, TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        GetSystemMetrics, KillTimer, PostQuitMessage, RegisterClassW, SetLayeredWindowAttributes,
        SetTimer, ShowWindow, TranslateMessage, LWA_ALPHA, MSG, SM_CXSCREEN, SW_SHOWNOACTIVATE,
        WM_DESTROY, WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    const OSD_W: i32 = 270;
    const OSD_H: i32 = 58;
    const OSD_DURATION_MS: u32 = 1500;
    const TIMER_CLOSE: usize = 1;

    static OSD_TEXT: Mutex<(String, String)> = Mutex::new((String::new(), String::new()));

    pub fn show(title: String, subtitle: String) {
        if let Ok(mut g) = OSD_TEXT.lock() {
            *g = (title, subtitle);
        }
        let _ = std::thread::Builder::new()
            .name("omenway-osd".into())
            .spawn(move || unsafe {
                let class_name = HSTRING::from("OmenwayClickThroughOsd");
                let hinst = GetModuleHandleW(None).unwrap_or_default();
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(osd_wnd_proc),
                    hInstance: hinst.into(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    ..zeroed()
                };
                let _ = RegisterClassW(&wc);

                let screen_w = GetSystemMetrics(SM_CXSCREEN);
                let x = (screen_w - OSD_W - 24).max(16);
                let y = 24;

                let ex_style = WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE;

                let Ok(hwnd) = CreateWindowExW(
                    ex_style,
                    PCWSTR(class_name.as_ptr()),
                    PCWSTR::null(),
                    WS_POPUP,
                    x,
                    y,
                    OSD_W,
                    OSD_H,
                    None,
                    None,
                    hinst,
                    None,
                ) else {
                    return;
                };

                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 232, LWA_ALPHA);
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                let _ = SetTimer(hwnd, TIMER_CLOSE, OSD_DURATION_MS, None);

                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            });
    }

    unsafe extern "system" fn osd_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe {
            match msg {
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    let bg = CreateSolidBrush(COLORREF(0x001E_160F)); // #0F161E (BGR)
                    let pen = CreatePen(PS_SOLID, 2, COLORREF(0x0048_1DE1)); // #E11D48 accent
                    let old_b = SelectObject(hdc, bg);
                    let old_p = SelectObject(hdc, pen);
                    let _ = RoundRect(hdc, 1, 1, OSD_W - 1, OSD_H - 1, 12, 12);

                    let _ = SetBkMode(hdc, TRANSPARENT);
                    let (title, sub) = OSD_TEXT
                        .lock()
                        .map(|g| g.clone())
                        .unwrap_or_else(|_| ("OMENWAY".into(), String::new()));

                    let font_face = HSTRING::from("Segoe UI");
                    let hfont_title = CreateFontW(
                        17, 0, 0, 0, 700, 0, 0, 0, 0, 0, 0, 0, 0, PCWSTR(font_face.as_ptr()),
                    );
                    let old_f = SelectObject(hdc, hfont_title);
                    let _ = SetTextColor(hdc, COLORREF(0x00FC_FAF8));
                    let mut r_top = RECT { left: 10, top: 8, right: OSD_W - 10, bottom: 30 };
                    let mut t_utf16: Vec<u16> = title.encode_utf16().collect();
                    let _ = DrawTextW(hdc, &mut t_utf16, &mut r_top, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

                    let hfont_sub = CreateFontW(
                        14, 0, 0, 0, 500, 0, 0, 0, 0, 0, 0, 0, 0, PCWSTR(font_face.as_ptr()),
                    );
                    let _ = SelectObject(hdc, hfont_sub);
                    let _ = SetTextColor(hdc, COLORREF(0x00B8_A394));
                    let mut r_bot = RECT { left: 10, top: 30, right: OSD_W - 10, bottom: OSD_H - 6 };
                    let mut s_utf16: Vec<u16> = sub.encode_utf16().collect();
                    let _ = DrawTextW(hdc, &mut s_utf16, &mut r_bot, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

                    let _ = SelectObject(hdc, old_f);
                    let _ = SelectObject(hdc, old_b);
                    let _ = SelectObject(hdc, old_p);
                    let _ = DeleteObject(hfont_title);
                    let _ = DeleteObject(hfont_sub);
                    let _ = DeleteObject(bg);
                    let _ = DeleteObject(pen);
                    let _ = EndPaint(hwnd, &ps);
                    LRESULT(0)
                }
                WM_TIMER => {
                    if wparam.0 == TIMER_CLOSE {
                        let _ = KillTimer(hwnd, TIMER_CLOSE);
                        let _ = DestroyWindow(hwnd);
                    }
                    LRESULT(0)
                }
                WM_DESTROY => {
                    PostQuitMessage(0);
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omen_key_allow_and_never_intercept_lists() {
        assert!(is_omen_keyboard_candidate(0x9D, 0x00));
        assert!(is_omen_keyboard_candidate(0x87, 0x00));
        assert!(is_omen_keyboard_candidate(0xB7, 0xE045));
        assert!(!is_omen_keyboard_candidate(0xB7, 0x0046)); // brightness/scroll conflict rejected
        assert!(!is_omen_keyboard_candidate(0x70, 0x00)); // F1 brightness rejected
        assert!(!is_omen_keyboard_candidate(0x2C, 0x00)); // PrintScreen rejected
        assert!(!is_omen_keyboard_candidate(0x91, 0x46)); // ScrollLock rejected
        assert!(!is_omen_keyboard_candidate(0xB7, 0x0021)); // Calculator rejected
    }

    #[test]
    fn hp_wmi_event_fail_closed_filtering() {
        assert_eq!(classify_hp_wmi_event(29, 8613), Some(HotkeyAction::OmenKeyPressed));
        assert_eq!(classify_hp_wmi_event(29, 8614), Some(HotkeyAction::CycleProfile));
        assert_eq!(classify_hp_wmi_event(29, 8610), None); // brightness
        assert_eq!(classify_hp_wmi_event(17, 8613), None); // non-OMEN eventId
    }

    #[test]
    fn debounce_blocks_rapid_duplicate_events() {
        LAST_OMEN_KEY_MS.store(0, Ordering::SeqCst);
        assert!(try_claim_omen_key_press(1000));
        assert!(!try_claim_omen_key_press(1150));
        assert!(try_claim_omen_key_press(1350));
    }
}
