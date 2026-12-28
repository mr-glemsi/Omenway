#![allow(dead_code)]

use crate::config::ProfileId;
use std::sync::mpsc::Sender;
use std::sync::OnceLock;

/// Events emitted from the Win32 system tray & hidden top-level message window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    ToggleMiniPopup,
    OpenMainWindow,
    SelectProfile(ProfileId),
    ToggleMaxFan,
    PowerAcDcChanged,
    PowerResumedFromSleep,
    SystemShutdown,
    QuitRequested,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayIconState {
    pub profile: ProfileId,
    pub failsafe_active: bool,
    pub live_temp_c: Option<u8>,
    pub update_available: bool,
}

impl Default for TrayIconState {
    fn default() -> Self {
        Self {
            profile: ProfileId::Balanced,
            failsafe_active: false,
            live_temp_c: None,
            update_available: false,
        }
    }
}

fn icon_gradient_rgb(state: TrayIconState) -> ([f32; 3], [f32; 3]) {
    if state.failsafe_active {
        ([239.0, 68.0, 68.0], [185.0, 28.0, 28.0]) // Crimson failsafe
    } else {
        match state.profile {
            ProfileId::Silent => ([56.0, 189.0, 248.0], [96.0, 165.0, 250.0]),      // Ice blue
            ProfileId::Balanced => ([16.0, 185.0, 129.0], [6.0, 182.0, 212.0]),     // Emerald -> Cyan
            ProfileId::Performance => ([249.0, 115.0, 22.0], [244.0, 63.0, 94.0]),  // Orange -> Coral
            ProfileId::Custom => ([168.0, 85.0, 247.0], [236.0, 72.0, 153.0]),      // Violet -> Pink
        }
    }
}

/// Anti-aliased SDF renderer for the Omenway squircle-gradient + double-diamond brand icon (RGBA).
pub fn render_brand_icon_rgba(size: usize, state: TrayIconState) -> Vec<u8> {
    let mut pixels = vec![0u8; size * size * 4];
    let (c1, c2) = icon_gradient_rgb(state);
    let s = size as f32;
    let half = s * 0.5;
    let pad = s * 0.04;
    let box_half = half - pad;
    let rad = (box_half * 2.0) * 0.28;
    let inner_box = box_half - rad;

    let outer_r = s * 0.265;
    let stroke_half = (s * 0.036).max(0.85);
    let inner_r = s * 0.11;

    // 4x4 supersampling for crisp edges at any icon size (16..256)
    for y in 0..size {
        for x in 0..size {
            let mut acc_r = 0.0f32;
            let mut acc_g = 0.0f32;
            let mut acc_b = 0.0f32;
            let mut acc_a = 0.0f32;

            for sy in 0..4 {
                for sx in 0..4 {
                    let px = x as f32 + (sx as f32 + 0.5) * 0.25;
                    let py = y as f32 + (sy as f32 + 0.5) * 0.25;
                    let dx = (px - half).abs();
                    let dy = (py - half).abs();

                    // Rounded square SDF
                    let qx = (dx - inner_box).max(0.0);
                    let qy = (dy - inner_box).max(0.0);
                    let sdf = (qx * qx + qy * qy).sqrt() - rad;
                    if sdf > 0.0 {
                        continue;
                    }

                    // Diagonal 135deg gradient
                    let t = ((px + py - 2.0 * pad) / (2.0 * (s - 2.0 * pad))).clamp(0.0, 1.0);
                    let mut r = c1[0] + (c2[0] - c1[0]) * t;
                    let mut g = c1[1] + (c2[1] - c1[1]) * t;
                    let mut b = c1[2] + (c2[2] - c1[2]) * t;

                    if state.live_temp_c.is_none() {
                        // L1 distance (diamond) from center, scaled by 1/sqrt(2) for true stroke width
                        let d_l1 = (dx + dy) * 0.70710677;
                        let out_d = outer_r * 0.70710677;
                        let in_d = inner_r * 0.70710677;
                        let on_outer_ring = (d_l1 - out_d).abs() <= stroke_half;
                        let on_inner_diamond = d_l1 <= in_d;
                        if on_outer_ring || on_inner_diamond {
                            r = 255.0;
                            g = 255.0;
                            b = 255.0;
                        }
                    }

                    acc_r += r;
                    acc_g += g;
                    acc_b += b;
                    acc_a += 1.0;
                }
            }

            if acc_a > 0.0 {
                let idx = (y * size + x) * 4;
                pixels[idx] = (acc_r / acc_a).round().clamp(0.0, 255.0) as u8;
                pixels[idx + 1] = (acc_g / acc_a).round().clamp(0.0, 255.0) as u8;
                pixels[idx + 2] = (acc_b / acc_a).round().clamp(0.0, 255.0) as u8;
                pixels[idx + 3] = ((acc_a / 16.0) * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    pixels
}

/// Pure-Rust 32×32 BGRA tray icon renderer matching the Omenway squircle-gradient brand icon:
/// - Active profile gradient (or crimson in thermal failsafe)
/// - Crisp white double-diamond brand mark (or 2-digit live CPU/GPU temperature readout)
/// - Optional amber `!` update badge in top-right corner
///
/// Base squircle surfaces are cached once so 3s live-temperature refreshes never redo 4x4 SDF math.
pub fn render_tray_icon_bgra(state: TrayIconState) -> Vec<u8> {
    const SIZE: usize = 32;
    let mut pixels = cached_base_bgra(state).to_vec();

    let white = [0xFFu8, 0xFF, 0xFF, 0xFF];
    if let Some(temp) = state.live_temp_c {
        let clamped = temp.min(99);
        let tens = clamped / 10;
        let ones = clamped % 10;
        draw_digit_3x5(&mut pixels, SIZE, tens, 7, 11, 2, white);
        draw_digit_3x5(&mut pixels, SIZE, ones, 17, 11, 2, white);
    }

    // Top-right "!" update badge when a newer GitHub Release exists
    if state.update_available {
        let badge_bg = [0x0B, 0x9E, 0xF5, 0xFF]; // Amber (#F59E0B)
        let dark = [0x0F, 0x0F, 0x0F, 0xFF];
        for y in 0..13 {
            for x in 19..32 {
                let cx = x as isize - 25;
                let cy = y as isize - 6;
                if cx * cx + cy * cy <= 36 {
                    set_px(&mut pixels, SIZE, x, y, badge_bg);
                }
            }
        }
        for y in 2..8 {
            set_px(&mut pixels, SIZE, 25, y, dark);
            set_px(&mut pixels, SIZE, 26, y, dark);
        }
        for y in 9..11 {
            set_px(&mut pixels, SIZE, 25, y, dark);
            set_px(&mut pixels, SIZE, 26, y, dark);
        }
    }

    pixels
}

fn cached_base_bgra(state: TrayIconState) -> &'static [u8] {
    const SIZE: usize = 32;
    static CACHE: OnceLock<[Vec<u8>; 10]> = OnceLock::new();
    let table = CACHE.get_or_init(|| {
        let variants = [
            (ProfileId::Silent, false),
            (ProfileId::Balanced, false),
            (ProfileId::Performance, false),
            (ProfileId::Custom, false),
            (ProfileId::Balanced, true),
        ];
        std::array::from_fn(|slot| {
            let (profile, failsafe) = variants[slot % 5];
            let for_temp = slot >= 5;
            let base_state = TrayIconState {
                profile,
                failsafe_active: failsafe,
                live_temp_c: if for_temp { Some(0) } else { None },
                update_available: false,
            };
            let rgba = render_brand_icon_rgba(SIZE, base_state);
            let mut pixels = vec![0u8; SIZE * SIZE * 4];
            for i in 0..(SIZE * SIZE) {
                let p = i * 4;
                pixels[p] = rgba[p + 2];     // B
                pixels[p + 1] = rgba[p + 1]; // G
                pixels[p + 2] = rgba[p];     // R
                pixels[p + 3] = rgba[p + 3]; // A
            }
            if for_temp {
                for y in 4..SIZE - 4 {
                    for x in 4..SIZE - 4 {
                        let idx = (y * SIZE + x) * 4;
                        if pixels[idx + 3] > 200 {
                            pixels[idx] = (pixels[idx] as u16 * 45 / 100) as u8;
                            pixels[idx + 1] = (pixels[idx + 1] as u16 * 45 / 100) as u8;
                            pixels[idx + 2] = (pixels[idx + 2] as u16 * 45 / 100) as u8;
                        }
                    }
                }
            }
            pixels
        })
    });

    let color_idx = if state.failsafe_active {
        4
    } else {
        match state.profile {
            ProfileId::Silent => 0,
            ProfileId::Balanced => 1,
            ProfileId::Performance => 2,
            ProfileId::Custom => 3,
        }
    };
    let offset = if state.live_temp_c.is_some() { 5 } else { 0 };
    &table[color_idx + offset]
}

fn set_px(buf: &mut [u8], size: usize, x: usize, y: usize, bgra: [u8; 4]) {
    if x < size && y < size {
        let idx = (y * size + x) * 4;
        buf[idx..idx + 4].copy_from_slice(&bgra);
    }
}

const FONT_3X5: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111], // 0
    [0b010, 0b110, 0b010, 0b010, 0b111], // 1
    [0b111, 0b001, 0b111, 0b100, 0b111], // 2
    [0b111, 0b001, 0b111, 0b001, 0b111], // 3
    [0b101, 0b101, 0b111, 0b001, 0b001], // 4
    [0b111, 0b100, 0b111, 0b001, 0b111], // 5
    [0b111, 0b100, 0b111, 0b101, 0b111], // 6
    [0b111, 0b001, 0b001, 0b010, 0b010], // 7
    [0b111, 0b101, 0b111, 0b101, 0b111], // 8
    [0b111, 0b101, 0b111, 0b001, 0b111], // 9
];

fn draw_digit_3x5(
    buf: &mut [u8],
    size: usize,
    digit: u8,
    ox: usize,
    oy: usize,
    scale: usize,
    color: [u8; 4],
) {
    let glyph = FONT_3X5[(digit % 10) as usize];
    for (row, bits) in glyph.iter().enumerate() {
        for col in 0..3 {
            if (bits >> (2 - col)) & 1 != 0 {
                for sy in 0..scale {
                    for sx in 0..scale {
                        set_px(buf, size, ox + col * scale + sx, oy + row * scale + sy, color);
                    }
                }
            }
        }
    }
}

/// Handle to send icon/tooltip updates or shutdown to the background Win32 tray thread.
#[derive(Clone)]
pub struct TrayController {
    #[cfg(windows)]
    hwnd_raw: isize,
}

impl TrayController {
    pub fn update_icon(&self, state: TrayIconState, tooltip: &str) {
        #[cfg(windows)]
        {
            win_tray::post_icon_update(self.hwnd_raw, state, tooltip);
        }
        #[cfg(not(windows))]
        {
            let _ = (state, tooltip);
        }
    }

    pub fn shutdown(&self) {
        #[cfg(windows)]
        {
            win_tray::post_quit(self.hwnd_raw);
        }
    }
}

/// Returns true if the user interacted with the system tray icon within the last `window_ms` ms.
/// Used by `MiniPopup`'s focus-loss watcher so clicking the tray icon to toggle or double-click
/// never races with taskbar focus theft.
pub fn recent_tray_click_within(window_ms: u64) -> bool {
    #[cfg(windows)]
    {
        win_tray::recent_tray_click_within(window_ms)
    }
    #[cfg(not(windows))]
    {
        let _ = window_ms;
        false
    }
}

/// Creates a Win32 `HICON` (as raw `isize`) from a 32x32 BGRA pixel buffer for setting on Slint windows.
#[cfg(windows)]
pub fn create_hicon_raw(bgra: &[u8]) -> Option<isize> {
    win_tray::create_hicon_raw(bgra)
}

/// Spawns the lightweight Win32 tray & system power/shutdown event window on a dedicated thread.
/// Runs with 0% idle CPU via blocking `GetMessageW`.
pub fn spawn_tray_thread(
    initial_state: TrayIconState,
    events_tx: Sender<TrayEvent>,
) -> Result<TrayController, String> {
    #[cfg(windows)]
    {
        win_tray::spawn(initial_state, events_tx)
    }
    #[cfg(not(windows))]
    {
        let _ = (initial_state, events_tx);
        Err("Windows only".into())
    }
}

#[cfg(windows)]
mod win_tray {
    use super::{render_tray_icon_bgra, TrayController, TrayEvent, TrayIconState};
    use crate::config::ProfileId;
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
    use std::sync::mpsc::{self, Sender};
    use std::sync::Mutex;
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        DIB_RGB_COLORS, HBITMAP,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::SystemInformation::GetTickCount64;
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
        NOTIFYICONDATAW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, AppendMenuW, CreateIconIndirect, CreatePopupMenu,
        CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow,
        DispatchMessageW, GetCursorPos, GetMessageW, PostMessageW, PostQuitMessage,
        RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, TrackPopupMenu,
        TranslateMessage, CS_DBLCLKS, CW_USEDEFAULT, HICON, ICONINFO, MF_SEPARATOR, MF_STRING,
        MSG, PBT_APMPOWERSTATUSCHANGE, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND,
        TPM_BOTTOMALIGN, TPM_LEFTALIGN, WM_APP, WM_COMMAND, WM_DESTROY, WM_LBUTTONDBLCLK,
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_NULL, WM_POWERBROADCAST, WM_QUERYENDSESSION,
        WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPED,
    };

    const WM_TRAYICON: u32 = WM_APP + 1;
    const WM_UPDATE_TRAY: u32 = WM_APP + 2;
    const WM_SHUTDOWN_TRAY: u32 = WM_APP + 3;
    const TRAY_UID: u32 = 1;

    const MENU_OPEN_MAIN: usize = 1001;
    const MENU_TOGGLE_POPUP: usize = 1002;
    const MENU_PROFILE_SILENT: usize = 1010;
    const MENU_PROFILE_BALANCED: usize = 1011;
    const MENU_PROFILE_PERF: usize = 1012;
    const MENU_PROFILE_CUSTOM: usize = 1013;
    const MENU_MAX_FAN: usize = 1020;
    const MENU_EXIT: usize = 1099;

    struct PendingUpdate {
        state: TrayIconState,
        tooltip: String,
    }

    static PENDING_UPDATE: Mutex<Option<PendingUpdate>> = Mutex::new(None);
    static TRAY_SENDER: Mutex<Option<Sender<TrayEvent>>> = Mutex::new(None);
    static CURRENT_HICON: Mutex<isize> = Mutex::new(0);
    static LAST_RENDERED_STATE: Mutex<Option<TrayIconState>> = Mutex::new(None);
    static LAST_TOOLTIP: Mutex<String> = Mutex::new(String::new());
    static WM_TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
    static LAST_TRAY_CLICK_TICK: AtomicU64 = AtomicU64::new(0);
    static IGNORE_NEXT_LBUTTONUP: AtomicBool = AtomicBool::new(false);

    pub fn recent_tray_click_within(window_ms: u64) -> bool {
        let last = LAST_TRAY_CLICK_TICK.load(Ordering::SeqCst);
        if last == 0 {
            return false;
        }
        let now = unsafe { GetTickCount64() };
        now.saturating_sub(last) <= window_ms
    }

    pub fn create_hicon_raw(bgra: &[u8]) -> Option<isize> {
        unsafe { create_hicon_from_bgra(bgra).map(|h| h.0 as isize) }
    }

    #[inline]
    unsafe fn mark_tray_click() {
        LAST_TRAY_CLICK_TICK.store(unsafe { GetTickCount64() }, Ordering::SeqCst);
    }

    #[inline]
    unsafe fn allow_own_foreground() {
        unsafe {
            let _ = AllowSetForegroundWindow(GetCurrentProcessId());
        }
    }

    pub fn spawn(
        initial_state: TrayIconState,
        events_tx: Sender<TrayEvent>,
    ) -> Result<TrayController, String> {
        if let Ok(mut g) = TRAY_SENDER.lock() {
            *g = Some(events_tx);
        }
        let (ready_tx, ready_rx) = mpsc::channel::<Result<isize, String>>();

        std::thread::Builder::new()
            .name("omenway-tray".into())
            .spawn(move || unsafe {
                let class_name = HSTRING::from("OmenwayTrayHostWindow");
                let hinstance = GetModuleHandleW(None).unwrap_or_default();
                let wc = WNDCLASSW {
                    style: CS_DBLCLKS,
                    lpfnWndProc: Some(wnd_proc),
                    hInstance: hinstance.into(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    ..zeroed()
                };
                let _ = RegisterClassW(&wc);

                // Top-level hidden window (NOT HWND_MESSAGE) so it receives WM_POWERBROADCAST & WM_QUERYENDSESSION!
                let hwnd = match CreateWindowExW(
                    Default::default(),
                    PCWSTR(class_name.as_ptr()),
                    PCWSTR(class_name.as_ptr()),
                    WS_OVERLAPPED,
                    CW_USEDEFAULT,
                    CW_USEDEFAULT,
                    0,
                    0,
                    None,
                    None,
                    hinstance,
                    None,
                ) {
                    Ok(h) => h,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("CreateWindowExW: {e}")));
                        return;
                    }
                };

                let taskbar_msg_name = HSTRING::from("TaskbarCreated");
                WM_TASKBAR_CREATED.store(
                    RegisterWindowMessageW(PCWSTR(taskbar_msg_name.as_ptr())),
                    Ordering::SeqCst,
                );

                add_tray_icon(hwnd, initial_state, "Omenway");
                let _ = ready_tx.send(Ok(hwnd.0 as isize));

                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                remove_tray_icon(hwnd);
                destroy_cached_icon();
            })
            .map_err(|e| format!("Failed to spawn tray thread: {e}"))?;

        let hwnd_raw = ready_rx
            .recv()
            .map_err(|e| format!("Tray thread init channel closed: {e}"))??;
        Ok(TrayController { hwnd_raw })
    }

    pub fn post_icon_update(hwnd_raw: isize, state: TrayIconState, tooltip: &str) {
        if let Ok(mut g) = PENDING_UPDATE.lock() {
            *g = Some(PendingUpdate {
                state,
                tooltip: tooltip.to_string(),
            });
        }
        unsafe {
            let _ = PostMessageW(HWND(hwnd_raw as *mut c_void), WM_UPDATE_TRAY, WPARAM(0), LPARAM(0));
        }
    }

    pub fn post_quit(hwnd_raw: isize) {
        unsafe {
            let _ = PostMessageW(HWND(hwnd_raw as *mut c_void), WM_SHUTDOWN_TRAY, WPARAM(0), LPARAM(0));
        }
    }

    fn emit(ev: TrayEvent) {
        if let Ok(g) = TRAY_SENDER.lock() {
            if let Some(ref tx) = *g {
                let _ = tx.send(ev);
            }
        }
    }

    unsafe fn create_hicon_from_bgra(bgra: &[u8]) -> Option<HICON> {
        unsafe {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: 32,
                    biHeight: -32, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..zeroed()
                },
                ..zeroed()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let hbm_color: HBITMAP =
                CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            if bits.is_null() {
                let _ = DeleteObject(hbm_color);
                return None;
            }
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());

            // 1-bpp monochrome mask (all zero = use alpha channel from 32-bpp DIB)
            let mask_bytes = [0u8; 32 * 4];
            let hbm_mask = CreateBitmap(32, 32, 1, 1, Some(mask_bytes.as_ptr() as *const c_void));

            let icon_info = ICONINFO {
                fIcon: true.into(),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: hbm_mask,
                hbmColor: hbm_color,
            };
            let hicon = CreateIconIndirect(&icon_info).ok();
            let _ = DeleteObject(hbm_color);
            let _ = DeleteObject(hbm_mask);
            hicon
        }
    }

    unsafe fn destroy_cached_icon() {
        if let Ok(mut g) = CURRENT_HICON.lock() {
            if *g != 0 {
                unsafe {
                    let _ = DestroyIcon(HICON(*g as *mut c_void));
                }
                *g = 0;
            }
        }
    }

    fn fill_tip(dst: &mut [u16; 128], tip: &str) {
        dst.fill(0);
        for (i, ch) in tip.encode_utf16().take(127).enumerate() {
            dst[i] = ch;
        }
    }

    unsafe fn add_tray_icon(hwnd: HWND, state: TrayIconState, tooltip: &str) {
        let bgra = render_tray_icon_bgra(state);
        let hicon = unsafe { create_hicon_from_bgra(&bgra) }.unwrap_or_default();
        let old_icon = CURRENT_HICON
            .lock()
            .ok()
            .map(|mut g| std::mem::replace(&mut *g, hicon.0 as isize))
            .unwrap_or(0);
        if let Ok(mut g) = LAST_RENDERED_STATE.lock() {
            *g = Some(state);
        }
        if let Ok(mut g) = LAST_TOOLTIP.lock() {
            *g = tooltip.to_string();
        }

        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_UID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAYICON,
            hIcon: hicon,
            ..unsafe { zeroed() }
        };
        fill_tip(&mut nid.szTip, tooltip);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
            if old_icon != 0 {
                let _ = DestroyIcon(HICON(old_icon as *mut c_void));
            }
        }
    }

    unsafe fn modify_tray_icon(hwnd: HWND, state: TrayIconState, tooltip: &str) {
        let state_changed = LAST_RENDERED_STATE
            .lock()
            .map(|g| *g != Some(state))
            .unwrap_or(true);
        let tip_changed = LAST_TOOLTIP
            .lock()
            .map(|g| g.as_str() != tooltip)
            .unwrap_or(true);
        if !state_changed && !tip_changed {
            return;
        }

        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_UID,
            uFlags: NIF_TIP,
            ..unsafe { zeroed() }
        };
        fill_tip(&mut nid.szTip, tooltip);

        let mut new_icon_opt: Option<HICON> = None;
        if state_changed {
            let bgra = render_tray_icon_bgra(state);
            if let Some(new_icon) = unsafe { create_hicon_from_bgra(&bgra) } {
                nid.uFlags |= NIF_ICON;
                nid.hIcon = new_icon;
                new_icon_opt = Some(new_icon);
            }
        }

        let ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() };
        if ok {
            if let Some(new_icon) = new_icon_opt {
                let old_icon = CURRENT_HICON
                    .lock()
                    .ok()
                    .map(|mut g| std::mem::replace(&mut *g, new_icon.0 as isize))
                    .unwrap_or(0);
                if old_icon != 0 {
                    unsafe {
                        let _ = DestroyIcon(HICON(old_icon as *mut c_void));
                    }
                }
            }
            if let Ok(mut g) = LAST_RENDERED_STATE.lock() {
                *g = Some(state);
            }
            if let Ok(mut g) = LAST_TOOLTIP.lock() {
                *g = tooltip.to_string();
            }
        } else {
            if let Some(new_icon) = new_icon_opt {
                unsafe {
                    let _ = DestroyIcon(new_icon);
                }
            }
            // Explorer restarted or tray registration was lost — re-add cleanly.
            unsafe { add_tray_icon(hwnd, state, tooltip) };
        }
    }

    unsafe fn remove_tray_icon(hwnd: HWND) {
        let nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_UID,
            ..unsafe { zeroed() }
        };
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }

    unsafe fn show_context_menu(hwnd: HWND) {
        unsafe {
            let Ok(hmenu) = CreatePopupMenu() else {
                return;
            };
            let add_item = |id: usize, text: &str| {
                let h = HSTRING::from(text);
                let _ = AppendMenuW(hmenu, MF_STRING, id, PCWSTR(h.as_ptr()));
            };
            add_item(MENU_OPEN_MAIN, "Open Omenway");
            add_item(MENU_TOGGLE_POPUP, "Quick Popup");
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            add_item(MENU_PROFILE_SILENT, "Silent");
            add_item(MENU_PROFILE_BALANCED, "Balanced");
            add_item(MENU_PROFILE_PERF, "Performance");
            add_item(MENU_PROFILE_CUSTOM, "Custom");
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            add_item(MENU_MAX_FAN, "Toggle Max Fan");
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            add_item(MENU_EXIT, "Exit (Restore Auto Fan)");

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let _ = TrackPopupMenu(
                hmenu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                pt.x,
                pt.y,
                0,
                hwnd,
                None,
            );
            let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(hmenu);
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe {
            match msg {
                WM_TRAYICON => {
                    let event = (lparam.0 & 0xFFFF) as u32;
                    match event {
                        WM_LBUTTONDOWN => {
                            mark_tray_click();
                        }
                        WM_LBUTTONDBLCLK => {
                            mark_tray_click();
                            IGNORE_NEXT_LBUTTONUP.store(true, Ordering::SeqCst);
                            allow_own_foreground();
                            emit(TrayEvent::OpenMainWindow);
                        }
                        WM_LBUTTONUP => {
                            mark_tray_click();
                            if IGNORE_NEXT_LBUTTONUP.swap(false, Ordering::SeqCst) {
                                return LRESULT(0);
                            }
                            // Fire immediately with zero timer lag; a follow-up double-click upgrades directly to MainWindow.
                            allow_own_foreground();
                            emit(TrayEvent::ToggleMiniPopup);
                        }
                        WM_RBUTTONUP => {
                            IGNORE_NEXT_LBUTTONUP.store(false, Ordering::SeqCst);
                            show_context_menu(hwnd);
                        }
                        _ => {}
                    }
                    LRESULT(0)
                }
                WM_COMMAND => {
                    let cmd = wparam.0 & 0xFFFF;
                    match cmd {
                        MENU_OPEN_MAIN => emit(TrayEvent::OpenMainWindow),
                        MENU_TOGGLE_POPUP => emit(TrayEvent::ToggleMiniPopup),
                        MENU_PROFILE_SILENT => emit(TrayEvent::SelectProfile(ProfileId::Silent)),
                        MENU_PROFILE_BALANCED => emit(TrayEvent::SelectProfile(ProfileId::Balanced)),
                        MENU_PROFILE_PERF => emit(TrayEvent::SelectProfile(ProfileId::Performance)),
                        MENU_PROFILE_CUSTOM => emit(TrayEvent::SelectProfile(ProfileId::Custom)),
                        MENU_MAX_FAN => emit(TrayEvent::ToggleMaxFan),
                        MENU_EXIT => emit(TrayEvent::QuitRequested),
                        _ => {}
                    }
                    LRESULT(0)
                }
                WM_UPDATE_TRAY => {
                    let pending = PENDING_UPDATE.lock().ok().and_then(|mut g| g.take());
                    if let Some(p) = pending {
                        modify_tray_icon(hwnd, p.state, &p.tooltip);
                    }
                    LRESULT(0)
                }
                WM_POWERBROADCAST => {
                    match wparam.0 as u32 {
                        PBT_APMPOWERSTATUSCHANGE => emit(TrayEvent::PowerAcDcChanged),
                        PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
                            emit(TrayEvent::PowerResumedFromSleep);
                        }
                        _ => {}
                    }
                    LRESULT(1)
                }
                WM_QUERYENDSESSION => {
                    emit(TrayEvent::SystemShutdown);
                    LRESULT(1)
                }
                WM_SHUTDOWN_TRAY => {
                    let _ = DestroyWindow(hwnd);
                    LRESULT(0)
                }
                WM_DESTROY => {
                    PostQuitMessage(0);
                    LRESULT(0)
                }
                other => {
                    let tb = WM_TASKBAR_CREATED.load(Ordering::Relaxed);
                    if tb != 0 && other == tb {
                        let st = LAST_RENDERED_STATE
                            .lock()
                            .ok()
                            .and_then(|g| *g)
                            .unwrap_or_default();
                        let tip = LAST_TOOLTIP
                            .lock()
                            .ok()
                            .map(|g| if g.is_empty() { "Omenway".to_string() } else { g.clone() })
                            .unwrap_or_else(|| "Omenway".to_string());
                        add_tray_icon(hwnd, st, &tip);
                        return LRESULT(0);
                    }
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_icon_renders_valid_32x32_bgra() {
        let plain = render_tray_icon_bgra(TrayIconState::default());
        assert_eq!(plain.len(), 32 * 32 * 4);
        assert!(plain.iter().any(|&b| b != 0));

        let with_temp_and_badge = render_tray_icon_bgra(TrayIconState {
            profile: ProfileId::Performance,
            failsafe_active: false,
            live_temp_c: Some(74),
            update_available: true,
        });
        assert_eq!(with_temp_and_badge.len(), 32 * 32 * 4);
        assert_ne!(plain, with_temp_and_badge);
    }
}
