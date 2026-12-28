use omenway::automation::game_detect::GameDetectEngine;
use omenway::automation::game_scanner::{self, DetectedGame};
use omenway::automation::hotkeys;
use omenway::automation::hp_services::HpServiceGuard;
use omenway::automation::power_events::PowerEventController;
use omenway::config::{
    AppConfig, AppProfileRule, ConfigStore, FanCurvePoint, ProfileConfig, ProfileId, ThemeMode,
    TrayTempSource, TurboBoostMode,
};
use omenway::hw::fan_engine::{format_fan_pct_rpm, wmi_level_to_percent, FanEngine};
use omenway::hw::gpu_display::{self, IdleSafeGpuMonitor, SystemUsageMonitor};
use omenway::hw::keyboard_rgb::{
    ActiveRgbBackend, KeyboardEffect, KeyboardRgbController, KeyboardRgbState,
};
use omenway::hw::power::{self, PowerSource};
use omenway::hw::wmi_bios::{GpuMode, HpWmiBios, MuxBackend};
use omenway::i18n::{detect_windows_dark_theme, Translations, SUPPORTED_LANGUAGES};
use omenway::tray::{self, TrayController, TrayIconState};
use omenway::updater::{self, UpdateInfo};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tao::dpi::{LogicalSize, PhysicalPosition};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop, EventLoopBuilder, EventLoopProxy};
use tao::platform::run_return::EventLoopExtRunReturn;
#[cfg(windows)]
use tao::platform::windows::{EventLoopBuilderExtWindows, WindowExtWindows};
use tao::window::{Icon, WindowBuilder};
use wry::{WebContext, WebViewBuilder};
#[cfg(windows)]
use wry::WebViewBuilderExtWindows;

const FLUENT_CSS: &str = include_str!("../web/fluent.css");
const MAIN_HTML_TPL: &str = include_str!("../web/main.html");
const MAIN_JS: &str = include_str!("../web/main.js");
const POPUP_HTML_TPL: &str = include_str!("../web/popup.html");
const POPUP_JS: &str = include_str!("../web/popup.js");

fn cached_main_html() -> &'static str {
    static HTML: OnceLock<String> = OnceLock::new();
    HTML.get_or_init(|| {
        MAIN_HTML_TPL
            .replace("/*__FLUENT_CSS__*/", FLUENT_CSS)
            .replace("/*__MAIN_JS__*/", MAIN_JS)
    })
}

fn cached_popup_html() -> &'static str {
    static HTML: OnceLock<String> = OnceLock::new();
    HTML.get_or_init(|| {
        POPUP_HTML_TPL
            .replace("/*__FLUENT_CSS__*/", FLUENT_CSS)
            .replace("/*__POPUP_JS__*/", POPUP_JS)
    })
}

#[derive(Debug)]
enum UiUserEvent {
    Ipc { session: u64, body: String },
    EvalJs { session: u64, script: String },
    ShowWindow { session: u64 },
    CloseWindow { session: u64 },
    UpgradeMiniToMain { session: u64 },
    SetDarkTitlebar { session: u64, dark: bool },
}

thread_local! {
    static UI_EVENT_LOOP: RefCell<Option<EventLoop<UiUserEvent>>> = const { RefCell::new(None) };
    static UI_WEB_CONTEXT: RefCell<Option<WebContext>> = const { RefCell::new(None) };
    static UI_WARM_POPUP: RefCell<Option<WarmPopup>> = const { RefCell::new(None) };
}

struct WarmPopup {
    window: tao::window::Window,
    webview: wry::WebView,
    hwnd: isize,
    ready: bool,
    is_dark: bool,
}

fn with_event_loop_and_context<R>(
    webview_dir: PathBuf,
    f: impl FnOnce(&mut EventLoop<UiUserEvent>, &mut WebContext) -> R,
) -> R {
    UI_EVENT_LOOP.with(|loop_slot| {
        UI_WEB_CONTEXT.with(|ctx_slot| {
            let mut loop_guard = loop_slot.borrow_mut();
            if loop_guard.is_none() {
                let mut builder = EventLoopBuilder::<UiUserEvent>::with_user_event();
                #[cfg(windows)]
                builder.with_any_thread(true);
                *loop_guard = Some(builder.build());
            }
            let mut ctx_guard = ctx_slot.borrow_mut();
            if ctx_guard.is_none() {
                *ctx_guard = Some(WebContext::new(Some(webview_dir)));
            }
            f(
                loop_guard.as_mut().expect("event loop initialized"),
                ctx_guard.as_mut().expect("web context initialized"),
            )
        })
    })
}

static NEXT_UI_SESSION: AtomicU64 = AtomicU64::new(1);
static ACTIVE_UI_SESSION: AtomicU64 = AtomicU64::new(0);
static ACTIVE_UI_PROXY: Mutex<Option<EventLoopProxy<UiUserEvent>>> = Mutex::new(None);

static MINI_POPUP_OPEN: AtomicBool = AtomicBool::new(false);
static MINI_POPUP_QUEUED: AtomicBool = AtomicBool::new(false);
static MINI_POPUP_OPEN_MAIN_REQ: AtomicBool = AtomicBool::new(false);

static MAIN_WINDOW_OPEN: AtomicBool = AtomicBool::new(false);
static MAIN_WINDOW_QUEUED: AtomicBool = AtomicBool::new(false);
static MAIN_WINDOW_HWND: AtomicIsize = AtomicIsize::new(0);
static MAIN_WINDOW_HICON: AtomicIsize = AtomicIsize::new(0);

pub fn is_mini_popup_open() -> bool {
    MINI_POPUP_OPEN.load(Ordering::SeqCst)
}

pub fn request_close_mini_popup() {
    if !MINI_POPUP_OPEN.load(Ordering::SeqCst) {
        return;
    }
    let session = ACTIVE_UI_SESSION.load(Ordering::SeqCst);
    if let Ok(guard) = ACTIVE_UI_PROXY.lock() {
        if let Some(ref proxy) = *guard {
            let _ = proxy.send_event(UiUserEvent::CloseWindow { session });
        }
    }
}

pub fn request_close_any_window() {
    let session = ACTIVE_UI_SESSION.load(Ordering::SeqCst);
    if session == 0 {
        return;
    }
    if let Ok(guard) = ACTIVE_UI_PROXY.lock() {
        if let Some(ref proxy) = *guard {
            let _ = proxy.send_event(UiUserEvent::CloseWindow { session });
        }
    }
}

pub fn request_upgrade_mini_to_main() {
    if !MINI_POPUP_OPEN.load(Ordering::SeqCst) {
        return;
    }
    MINI_POPUP_OPEN_MAIN_REQ.store(true, Ordering::SeqCst);
    let session = ACTIVE_UI_SESSION.load(Ordering::SeqCst);
    if let Ok(guard) = ACTIVE_UI_PROXY.lock() {
        if let Some(ref proxy) = *guard {
            let _ = proxy.send_event(UiUserEvent::UpgradeMiniToMain { session });
        }
    }
}

pub fn is_main_window_open() -> bool {
    MAIN_WINDOW_OPEN.load(Ordering::SeqCst)
}

pub fn focus_main_window() {
    #[cfg(windows)]
    {
        let raw = MAIN_WINDOW_HWND.load(Ordering::SeqCst);
        if raw != 0 {
            win_focus::bring_hwnd_to_front(raw, true);
        }
    }
}

enum UiThreadCmd {
    WarmupPopup,
    ToggleMiniPopup,
    OpenMainWindow,
    Shutdown,
}

/// Non-blocking handle to the dedicated STA UI thread (`omenway-ui`).
/// Keeps `main.rs`'s daemon loop 100% responsive even while a WebView2 window is open.
#[derive(Clone)]
pub struct UiController {
    tx: mpsc::Sender<UiThreadCmd>,
}

impl UiController {
    /// Pre-warms the hidden MiniPopup WebView2 surface after startup so even the first tray click
    /// opens smoothly in <16ms with zero WebView2 cold-start stutter.
    pub fn warmup_popup(&self) {
        let _ = self.tx.send(UiThreadCmd::WarmupPopup);
    }

    pub fn toggle_mini_popup(&self) {
        if is_mini_popup_open() {
            request_close_mini_popup();
            return;
        }
        if is_main_window_open() {
            focus_main_window();
            return;
        }
        if MAIN_WINDOW_QUEUED.load(Ordering::SeqCst) {
            return;
        }
        if !MINI_POPUP_QUEUED.swap(true, Ordering::SeqCst) {
            let _ = self.tx.send(UiThreadCmd::ToggleMiniPopup);
        }
    }

    pub fn open_main_window(&self) {
        if is_main_window_open() {
            focus_main_window();
            return;
        }
        if is_mini_popup_open() {
            request_upgrade_mini_to_main();
            return;
        }
        if MINI_POPUP_QUEUED.load(Ordering::SeqCst) {
            // Double-click arrived before the queued popup started: upgrade directly to MainWindow.
            MINI_POPUP_OPEN_MAIN_REQ.store(true, Ordering::SeqCst);
            return;
        }
        if !MAIN_WINDOW_QUEUED.swap(true, Ordering::SeqCst) {
            let _ = self.tx.send(UiThreadCmd::OpenMainWindow);
        }
    }

    pub fn shutdown(&self) {
        request_close_any_window();
        let _ = self.tx.send(UiThreadCmd::Shutdown);
    }
}

pub fn spawn_ui_thread(
    state: Arc<Mutex<SharedAppState>>,
    tray: TrayController,
    diag_builder: impl Fn(&ConfigStore) -> String + Send + Sync + 'static,
    hp_stop_fn: impl Fn() -> String + Send + Sync + 'static,
    hp_restore_fn: impl Fn() -> String + Send + Sync + 'static,
    request_quit: impl Fn() + Send + Sync + 'static,
) -> Result<UiController, String> {
    let (tx, rx) = mpsc::channel::<UiThreadCmd>();
    let diag_builder: Arc<dyn Fn(&ConfigStore) -> String + Send + Sync> = Arc::new(diag_builder);
    let hp_stop_fn: Arc<dyn Fn() -> String + Send + Sync> = Arc::new(hp_stop_fn);
    let hp_restore_fn: Arc<dyn Fn() -> String + Send + Sync> = Arc::new(hp_restore_fn);
    let request_quit: Arc<dyn Fn() + Send + Sync> = Arc::new(request_quit);

    std::thread::Builder::new()
        .name("omenway-ui".into())
        .spawn(move || {
            while let Ok(cmd) = rx.recv() {
                match cmd {
                    UiThreadCmd::Shutdown => break,
                    UiThreadCmd::WarmupPopup => {
                        let _ = warmup_mini_popup(Arc::clone(&state));
                    }
                    UiThreadCmd::ToggleMiniPopup => {
                        MINI_POPUP_QUEUED.store(false, Ordering::SeqCst);
                        if MINI_POPUP_OPEN_MAIN_REQ.swap(false, Ordering::SeqCst) {
                            let _ = run_main_window_arc(
                                Arc::clone(&state),
                                tray.clone(),
                                Arc::clone(&diag_builder),
                                Arc::clone(&hp_stop_fn),
                                Arc::clone(&hp_restore_fn),
                                Arc::clone(&request_quit),
                            );
                        } else if let Ok(MiniPopupOutcome::OpenMainWindow) =
                            run_mini_popup(Arc::clone(&state), tray.clone())
                        {
                            let _ = run_main_window_arc(
                                Arc::clone(&state),
                                tray.clone(),
                                Arc::clone(&diag_builder),
                                Arc::clone(&hp_stop_fn),
                                Arc::clone(&hp_restore_fn),
                                Arc::clone(&request_quit),
                            );
                        }
                    }
                    UiThreadCmd::OpenMainWindow => {
                        MAIN_WINDOW_QUEUED.store(false, Ordering::SeqCst);
                        let _ = run_main_window_arc(
                            Arc::clone(&state),
                            tray.clone(),
                            Arc::clone(&diag_builder),
                            Arc::clone(&hp_stop_fn),
                            Arc::clone(&hp_restore_fn),
                            Arc::clone(&request_quit),
                        );
                    }
                }
            }
            // Drop thread-local WarmPopup, WebContext & EventLoop cleanly before thread exit
            UI_WARM_POPUP.with(|s| {
                let _ = s.borrow_mut().take();
            });
            UI_WEB_CONTEXT.with(|s| {
                let _ = s.borrow_mut().take();
            });
            UI_EVENT_LOOP.with(|s| {
                let _ = s.borrow_mut().take();
            });
        })
        .map_err(|e| format!("Failed to spawn UI thread: {e}"))?;

    Ok(UiController { tx })
}

#[cfg(windows)]
mod win_focus {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
        DWMWCP_ROUND,
    };
    use windows::Win32::Graphics::Gdi::{
        CreateSolidBrush, GetMonitorInfoW, MonitorFromPoint, MONITORINFO,
        MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::System::Memory::{
        SetProcessWorkingSetSizeEx, SETPROCESSWORKINGSETSIZEEX_FLAGS,
    };
    use windows::Win32::System::Threading::{
        AttachThreadInput, GetCurrentProcess, GetCurrentThreadId,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, DestroyIcon, FindWindowW, GetCursorPos, GetForegroundWindow,
        GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic, SendMessageW,
        SetClassLongPtrW, SetForegroundWindow, SetWindowLongW, SetWindowPos, ShowWindow,
        SystemParametersInfoW, GCLP_HBRBACKGROUND, GWL_EXSTYLE, GWL_STYLE, HICON, ICON_BIG,
        ICON_SMALL, SPI_GETWORKAREA, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
        SW_RESTORE, SW_SHOW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_SETICON, WS_EX_APPWINDOW,
        WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_THICKFRAME,
    };

    static DARK_BG_BRUSH: AtomicIsize = AtomicIsize::new(0);
    static LIGHT_BG_BRUSH: AtomicIsize = AtomicIsize::new(0);

    fn cached_bg_brush(is_dark: bool) -> isize {
        let slot = if is_dark { &DARK_BG_BRUSH } else { &LIGHT_BG_BRUSH };
        let existing = slot.load(Ordering::Relaxed);
        if existing != 0 {
            return existing;
        }
        // Win32 COLORREF is 0x00BBGGRR: dark #18191F (24,25,31), light #F3F4F8 (243,244,248)
        let color = if is_dark {
            COLORREF(0x001F_1918)
        } else {
            COLORREF(0x00F8_F4F3)
        };
        let created = unsafe { CreateSolidBrush(color).0 as isize };
        if created != 0 {
            let _ = slot.compare_exchange(0, created, Ordering::SeqCst, Ordering::Relaxed);
        }
        slot.load(Ordering::Relaxed)
    }

    pub fn foreground_hwnd_raw() -> isize {
        unsafe { GetForegroundWindow().0 as isize }
    }

    /// Hints Windows to trim unused pages from this process when UI windows close/hide.
    pub fn trim_own_working_set() {
        unsafe {
            let _ = SetProcessWorkingSetSizeEx(
                GetCurrentProcess(),
                usize::MAX,
                usize::MAX,
                SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
            );
        }
    }

    pub fn is_hwnd_or_own_foreground(target_hwnd: isize) -> bool {
        unsafe {
            let fg = GetForegroundWindow();
            if fg.0.is_null() {
                return false;
            }
            if fg.0 as isize == target_hwnd {
                return true;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, Some(&mut pid));
            pid == std::process::id()
        }
    }

    pub fn bring_hwnd_to_front(hwnd_raw: isize, restore_if_minimized: bool) {
        unsafe {
            let hwnd = HWND(hwnd_raw as *mut c_void);
            if hwnd.0.is_null() {
                return;
            }
            if restore_if_minimized && IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            let fg = GetForegroundWindow();
            let cur_tid = GetCurrentThreadId();
            let fg_tid = if !fg.0.is_null() {
                GetWindowThreadProcessId(fg, None)
            } else {
                0
            };
            let attached = fg_tid != 0
                && fg_tid != cur_tid
                && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            if attached {
                let _ = AttachThreadInput(cur_tid, fg_tid, false);
            }
        }
    }

    pub fn apply_fluent_dwm(hwnd_raw: isize, is_dark: bool) {
        unsafe {
            let hwnd = HWND(hwnd_raw as *mut c_void);
            if hwnd.0.is_null() {
                return;
            }
            let dark_val = BOOL::from(is_dark);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark_val as *const _ as *const c_void,
                size_of::<BOOL>() as u32,
            );
            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as *const c_void,
                size_of::<u32>() as u32,
            );
            // Replace tao's default white class brush so Win32 never paints a white flash frame
            // while WebView2 wakes its DComp surface.
            let brush = cached_bg_brush(is_dark);
            if brush != 0 {
                let _ = SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, brush);
            }
        }
    }

    pub fn make_tool_window(hwnd_raw: isize) {
        unsafe {
            let hwnd = HWND(hwnd_raw as *mut c_void);
            if hwnd.0.is_null() {
                return;
            }
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
            let new_ex = (ex | WS_EX_TOOLWINDOW.0 as i32) & !(WS_EX_APPWINDOW.0 as i32);
            let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, new_ex);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED,
            );
        }
    }

    pub fn ensure_resizable_maximizable(hwnd_raw: isize) {
        unsafe {
            let hwnd = HWND(hwnd_raw as *mut c_void);
            if hwnd.0.is_null() {
                return;
            }
            let style = GetWindowLongW(hwnd, GWL_STYLE);
            let new_style = style | (WS_MAXIMIZEBOX.0 as i32) | (WS_THICKFRAME.0 as i32);
            if new_style != style {
                let _ = SetWindowLongW(hwnd, GWL_STYLE, new_style);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED,
                );
            }
        }
    }

    pub fn set_window_icon_raw(hwnd_raw: isize, hicon_raw: isize) {
        unsafe {
            let hwnd = HWND(hwnd_raw as *mut c_void);
            if hwnd.0.is_null() || hicon_raw == 0 {
                return;
            }
            let _ = SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_SMALL as usize), LPARAM(hicon_raw));
            let _ = SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_BIG as usize), LPARAM(hicon_raw));
        }
    }

    pub fn destroy_hicon_raw(hicon_raw: isize) {
        if hicon_raw != 0 {
            unsafe {
                let _ = DestroyIcon(HICON(hicon_raw as *mut c_void));
            }
        }
    }

    /// Positions the tray flyout cleanly above the Windows taskbar (including floating/custom taskbars
    /// like Windhawk/TranslucentTB where `rcWork.bottom` may reach the screen edge).
    pub fn compute_popup_position(actual_w: i32, actual_h: i32, scale: f64) -> Option<(i32, i32)> {
        let mut work = RECT::default();
        let mut mon = RECT::default();
        let mut cursor = POINT::default();
        let has_cursor = unsafe { GetCursorPos(&mut cursor).is_ok() };

        let mut got_mon = false;
        if has_cursor {
            unsafe {
                let hmon = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
                if !hmon.is_invalid() {
                    let mut mi = MONITORINFO {
                        cbSize: size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                        work = mi.rcWork;
                        mon = mi.rcMonitor;
                        got_mon = true;
                    }
                }
            }
        }
        if !got_mon {
            let ok = unsafe {
                SystemParametersInfoW(
                    SPI_GETWORKAREA,
                    0,
                    Some(&mut work as *mut RECT as *mut c_void),
                    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                )
                .is_ok()
            };
            if !ok {
                return None;
            }
            mon = work;
        }

        // Probe the actual taskbar HWND (`Shell_TrayWnd`) top edge so the popup always floats above it.
        let mut bottom_anchor = work.bottom;
        unsafe {
            let cls = HSTRING::from("Shell_TrayWnd");
            if let Ok(tb_hwnd) = FindWindowW(PCWSTR(cls.as_ptr()), PCWSTR::null()) {
                if !tb_hwnd.0.is_null() {
                    let mut tb = RECT::default();
                    if GetWindowRect(tb_hwnd, &mut tb).is_ok() {
                        let mon_mid_y = mon.top + (mon.bottom - mon.top) / 2;
                        let same_monitor =
                            tb.right > mon.left && tb.left < mon.right && tb.bottom <= mon.bottom + 8;
                        if same_monitor && tb.top >= mon_mid_y && tb.top < mon.bottom {
                            bottom_anchor = bottom_anchor.min(tb.top);
                        }
                    }
                }
            }
        }

        // Fallback guard if a floating/auto-hide taskbar didn't reserve rcWork or wasn't on this monitor
        let reserved_bottom = mon.bottom - bottom_anchor;
        let min_taskbar_clearance = (56.0 * scale).round() as i32;
        if reserved_bottom < (36.0 * scale).round() as i32 {
            bottom_anchor = mon.bottom - min_taskbar_clearance;
        }

        let margin_x = (12.0 * scale).round() as i32;
        let margin_y = (16.0 * scale).round() as i32;
        let max_x = (work.right - actual_w - margin_x).max(work.left + margin_x);

        let x = if has_cursor {
            (cursor.x - actual_w / 2).clamp(work.left + margin_x, max_x)
        } else {
            max_x
        };
        let y = (bottom_anchor - actual_h - margin_y).max(work.top + margin_y);
        Some((x, y))
    }

    pub fn compute_centered_position(win_w: i32, win_h: i32, scale: f64) -> Option<(i32, i32)> {
        let mut work = RECT::default();
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some(&mut work as *mut RECT as *mut c_void),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .is_ok()
        };
        if !ok {
            return None;
        }
        let pw = (win_w as f64 * scale).round() as i32;
        let ph = (win_h as f64 * scale).round() as i32;
        let work_w = work.right - work.left;
        let work_h = work.bottom - work.top;
        let x = work.left + ((work_w - pw) / 2).max(0);
        let y = work.top + ((work_h - ph) / 2).max(0);
        Some((x, y))
    }
}

pub struct SharedAppState {
    pub store: ConfigStore,
    pub config: AppConfig,
    pub wmi: HpWmiBios,
    pub fan_engine: FanEngine,
    pub gpu_monitor: Arc<IdleSafeGpuMonitor>,
    pub keyboard_rgb: KeyboardRgbController,
    pub hp_guard: HpServiceGuard,
    pub power_events: PowerEventController,
    pub game_detect: GameDetectEngine,
    pub update_available: bool,
    pub update_version: String,
    pub pending_update: Option<UpdateInfo>,
    pub hp_services_summary: String,
    pub kbd_light_on: bool,
    pub detected_games: Vec<DetectedGame>,
    pub games_scanned_once: bool,
    pub last_tray_temp: Option<u8>,
    pub cached_hz_label: String,
    pub startup_task_enabled: bool,
    pub system_turbo_cache: TurboBoostMode,
}

impl SharedAppState {
    pub fn new(store: ConfigStore, config: AppConfig, wmi: HpWmiBios) -> Self {
        let pcfg = config.profiles.get(config.active_profile).clone();
        let max_lvl = wmi.capabilities().max_fan_level;
        let fan_engine = FanEngine::new(
            config.active_profile,
            &pcfg,
            max_lvl,
            config.advanced.clone(),
        );
        let mut keyboard_rgb = KeyboardRgbController::probe(&wmi);
        keyboard_rgb.load_state(KeyboardRgbState {
            enabled: config.keyboard.enabled,
            brightness_pct: config.keyboard.brightness_pct,
            effect: KeyboardEffect::from_ui_index(config.keyboard.effect),
            zone_colors: config.keyboard.zone_colors,
        });
        let kbd_light_on = config.keyboard.enabled;
        let hp_guard = HpServiceGuard::new(&store.data_dir);
        let hp_services_summary = hp_guard.summary_line();
        let initial_power = power::read_battery_telemetry()
            .map(|b| b.power_source)
            .unwrap_or(PowerSource::Unknown);
        let cached_hz_label = gpu_display::query_primary_panel()
            .map(|p| format!("{} Hz", p.current_hz))
            .unwrap_or_else(|_| "144 Hz".into());
        let startup_task_enabled = updater::is_startup_task_registered();
        let system_turbo_cache = power::get_turbo_boost_mode()
            .map(|(ac, _)| ac)
            .unwrap_or(TurboBoostMode::Disabled);
        hotkeys::set_omen_key_enabled(config.automation.omen_key_enabled);

        Self {
            store,
            config,
            wmi,
            fan_engine,
            gpu_monitor: Arc::new(IdleSafeGpuMonitor::new()),
            keyboard_rgb,
            hp_guard,
            power_events: PowerEventController::new(initial_power),
            game_detect: GameDetectEngine::default(),
            update_available: false,
            update_version: String::new(),
            pending_update: None,
            hp_services_summary,
            kbd_light_on,
            detected_games: Vec::new(),
            games_scanned_once: false,
            last_tray_temp: None,
            cached_hz_label,
            startup_task_enabled,
            system_turbo_cache,
        }
    }

    /// Returns the profile's explicit Turbo Boost override if set by the user,
    /// otherwise the cached live Windows Turbo Boost setting.
    pub fn effective_turbo(&self, profile: ProfileId) -> TurboBoostMode {
        self.config
            .profiles
            .get(profile)
            .turbo_boost
            .unwrap_or(self.system_turbo_cache)
    }

    pub fn show_osd_if_enabled(&self, title: &str, subtitle: &str) {
        if self.config.automation.osd_enabled {
            hotkeys::show_clickthrough_osd(title, subtitle);
        }
    }

    /// Manual user-initiated profile switch: clears any active game-detect auto-override
    /// so leaving a window later will never revert the user's explicit selection.
    pub fn apply_profile(&mut self, profile: ProfileId) -> Result<String, String> {
        self.apply_profile_internal(profile, true)
    }

    /// Automated profile switch (game detect / AC-DC / startup / sleep recovery).
    pub fn apply_profile_auto(&mut self, profile: ProfileId) -> Result<String, String> {
        self.apply_profile_internal(profile, false)
    }

    fn apply_profile_internal(
        &mut self,
        profile: ProfileId,
        is_manual: bool,
    ) -> Result<String, String> {
        if is_manual {
            self.game_detect.on_manual_override();
        }
        let pcfg = self.config.profiles.get(profile).clone();
        let mut notes = Vec::new();

        let snap = self.fan_engine.snapshot();
        let action = self.fan_engine.set_profile(profile, &pcfg);
        if self.wmi.is_available() {
            // Apply BIOS GPU power policy (0x22 cTGP + PPAB) so Silent/Balanced/Performance
            // actually change hardware power & thermal limits on Victus-S (8BD4) and OMEN boards.
            let (ctgp, ppab) = match profile {
                ProfileId::Silent => (false, false),
                ProfileId::Balanced => (false, true),
                ProfileId::Performance | ProfileId::Custom => (true, true),
            };
            let _ = self.wmi.set_gpu_power_mode(ctgp, ppab);

            let cleared_max = matches!(action, omenway::hw::fan_engine::FanAction::ClearMaxForCurve);
            match self.fan_engine.apply_action(action, &self.wmi) {
                Ok(()) => {
                    if self.fan_engine.is_auto_or_curve_active() {
                        // Align BIOS thermal mode (already aligned if ClearMaxForCurve just ran),
                        // then immediately apply profile fan level (both AUTO & MANUAL).
                        if !cleared_max {
                            let _ = self
                                .wmi
                                .set_fan_mode(omenway::hw::fan_engine::profile_to_fan_mode(profile));
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        if let Err(e) = self.apply_curve_now() {
                            notes.push(format!("Curve WMI err({e})"));
                        }
                    }
                    notes.push(format!("Fan={:?}", self.fan_engine.status().mode));
                }
                Err(e) => {
                    self.fan_engine.restore_snapshot(snap);
                    notes.push(format!("WMI err({e})"));
                }
            }
        } else {
            notes.push("WMI=unavailable".into());
        }

        if let Some(ref guid) = pcfg.windows_power_plan_guid {
            if let Err(e) = power::set_active_power_scheme(guid) {
                notes.push(format!("PowerPlan err({e})"));
            }
        }

        if let Some(turbo) = pcfg.turbo_boost {
            match power::set_turbo_boost_mode(turbo) {
                Ok(()) => {
                    self.system_turbo_cache = turbo;
                    notes.push(format!("Turbo={turbo:?}"));
                }
                Err(e) => notes.push(format!("Turbo err({e})")),
            }
        } else if let Ok((ac, _)) = power::get_turbo_boost_mode() {
            self.system_turbo_cache = ac;
        }

        self.config.active_profile = profile;
        // Persist immediately on manual user selection; skip SSD flush on transient auto-switches
        if is_manual {
            if let Err(e) = self.store.save(&self.config) {
                notes.push(format!("Save err({e})"));
            }
        }

        Ok(format!("Profile={} ({})", profile.as_str(), notes.join(", ")))
    }

    /// Immediately evaluates and applies the active custom curve without waiting for the 3s watchdog.
    pub fn apply_curve_now(&mut self) -> Result<(), String> {
        if !self.wmi.is_available() {
            return Ok(());
        }
        let cpu_t = self.wmi.get_cpu_temp();
        let gpu_t = if !self.gpu_monitor.probe_power_state().is_asleep() {
            self.gpu_monitor.sample_if_awake(false).temp_c
        } else {
            None
        };
        let action = self.fan_engine.evaluate_tick(Instant::now(), cpu_t, gpu_t);
        self.fan_engine
            .apply_action(action, &self.wmi)
            .map_err(|e| e.to_string())
    }

    pub fn apply_turbo(&mut self, mode: TurboBoostMode) -> Result<String, String> {
        power::set_turbo_boost_mode(mode).map_err(|e| e.to_string())?;
        self.system_turbo_cache = mode;
        self.config
            .profiles
            .get_mut(self.config.active_profile)
            .turbo_boost = Some(mode);
        let _ = self.store.save(&self.config);
        Ok(format!("Turbo={mode:?}"))
    }

    pub fn toggle_max_fan(&mut self, enabled: bool) -> Result<(), String> {
        self.game_detect.on_manual_override();
        self.apply_max_fan_internal(enabled)
    }

    pub fn apply_max_fan_internal(&mut self, enabled: bool) -> Result<(), String> {
        if !enabled && self.fan_engine.status().failsafe_active {
            return Err("Thermal failsafe active — Max Fan locked until temperatures drop.".into());
        }
        let snap = self.fan_engine.snapshot();
        let action = self.fan_engine.set_max_fan(enabled);
        if let Err(e) = self.fan_engine.apply_action(action, &self.wmi) {
            self.fan_engine.restore_snapshot(snap);
            return Err(e.to_string());
        }
        if !enabled && self.fan_engine.is_auto_or_curve_active() {
            let _ = self.apply_curve_now();
        }
        Ok(())
    }

    pub fn toggle_min_fan(&mut self, enabled: bool) -> Result<(), String> {
        self.game_detect.on_manual_override();
        self.apply_min_fan_internal(enabled)
    }

    pub fn apply_min_fan_internal(&mut self, enabled: bool) -> Result<(), String> {
        if self.fan_engine.status().failsafe_active {
            return Err("Thermal failsafe active — fan override blocked.".into());
        }
        let snap = self.fan_engine.snapshot();
        let action = self.fan_engine.set_min_fan(enabled);
        if let Err(e) = self.fan_engine.apply_action(action, &self.wmi) {
            self.fan_engine.restore_snapshot(snap);
            return Err(e.to_string());
        }
        if !enabled && self.fan_engine.is_auto_or_curve_active() {
            let _ = self.apply_curve_now();
        }
        Ok(())
    }

    pub fn set_fan_auto(&mut self) -> Result<(), String> {
        self.game_detect.on_manual_override();
        if self.fan_engine.status().failsafe_active {
            return Err("Thermal failsafe active — Auto Fan blocked until temperatures drop.".into());
        }
        let active = self.config.active_profile;
        let prev_curve = self.config.profiles.get(active).custom_curve_enabled;
        let snap = self.fan_engine.snapshot();
        self.config.profiles.get_mut(active).custom_curve_enabled = false;
        let action = self.fan_engine.set_auto_fan();
        if let Err(e) = self.fan_engine.apply_action(action, &self.wmi) {
            self.fan_engine.restore_snapshot(snap);
            self.config.profiles.get_mut(active).custom_curve_enabled = prev_curve;
            return Err(e.to_string());
        }
        if self.wmi.is_available() {
            let _ = self
                .wmi
                .set_fan_mode(omenway::hw::fan_engine::profile_to_fan_mode(active));
            std::thread::sleep(Duration::from_millis(50));
            let _ = self.apply_curve_now();
        }
        let _ = self.store.save(&self.config);
        Ok(())
    }

    pub fn tray_state(&self, live_temp_c: Option<u8>) -> TrayIconState {
        let effective_temp = if self.config.ui.tray_live_temp == TrayTempSource::Off {
            None
        } else {
            live_temp_c
        };
        TrayIconState {
            profile: self.config.active_profile,
            failsafe_active: self.fan_engine.status().failsafe_active,
            live_temp_c: effective_temp,
            update_available: self.update_available,
        }
    }

    pub fn tray_state_cached(&self) -> TrayIconState {
        self.tray_state(self.last_tray_temp)
    }

    pub fn format_status(&self) -> String {
        use std::fmt::Write as _;
        let st = self.fan_engine.status();
        let mut s = format!(
            "profile={} fan_mode={:?} target={}%(lvl={}) storage={:?} wmi={}",
            self.config.active_profile.as_str(),
            st.mode,
            st.target_percent,
            st.target_wmi_level,
            self.store.mode,
            self.wmi.is_available()
        );
        if let Some(ct) = self.wmi.get_cpu_temp() {
            let _ = write!(s, " cpu={ct}C");
        }
        if self.wmi.is_available() {
            if let Ok(((l1, l2), (r1, r2))) = self.wmi.get_fan_levels_and_rpms() {
                let _ = write!(s, " fans={r1}/{r2}RPM(lvl={l1}/{l2})");
            }
        }
        if let Ok((ac, dc)) = power::get_turbo_boost_mode() {
            let _ = write!(s, " turbo={ac:?}/{dc:?}");
        }
        if let Ok(bat) = power::read_battery_telemetry() {
            let _ = write!(s, " power={:?}", bat.power_source);
            if let Some(pct) = bat.charge_percent {
                let _ = write!(s, " bat={pct}%");
            }
            if let Some(w) = bat.rate_watts {
                let _ = write!(s, " rate={w:+.1}W");
            }
        }
        let dgpu = self.gpu_monitor.probe_power_state();
        let _ = write!(s, " dgpu={dgpu:?}");
        if !dgpu.is_asleep() {
            if let Some(gt) = self.gpu_monitor.sample_if_awake(false).temp_c {
                let _ = write!(s, " gpu={gt}C");
            }
        }
        s
    }
}

pub fn profile_to_idx(p: ProfileId) -> i32 {
    match p {
        ProfileId::Silent => 0,
        ProfileId::Balanced => 1,
        ProfileId::Performance => 2,
        ProfileId::Custom => 3,
    }
}

pub fn idx_to_profile(idx: i32) -> ProfileId {
    match idx {
        0 => ProfileId::Silent,
        1 => ProfileId::Balanced,
        2 => ProfileId::Performance,
        _ => ProfileId::Custom,
    }
}

fn turbo_to_idx(t: TurboBoostMode) -> i32 {
    match t {
        TurboBoostMode::Disabled => 0,
        TurboBoostMode::Efficient => 1,
        TurboBoostMode::Aggressive => 2,
    }
}

fn idx_to_turbo(idx: i32) -> TurboBoostMode {
    match idx {
        0 => TurboBoostMode::Disabled,
        1 => TurboBoostMode::Efficient,
        _ => TurboBoostMode::Aggressive,
    }
}

fn resolve_is_dark(mode: ThemeMode) -> bool {
    match mode {
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
        ThemeMode::System => detect_windows_dark_theme(),
    }
}

fn translations_json(t: &Translations) -> Value {
    let mut m = serde_json::Map::with_capacity(64);
    for (k, v) in [
        ("nav_overview", &t.nav_overview),
        ("nav_fan_power", &t.nav_fan_power),
        ("nav_gpu_display", &t.nav_gpu_display),
        ("nav_keyboard", &t.nav_keyboard),
        ("nav_automation", &t.nav_automation),
        ("nav_settings", &t.nav_settings),
        ("nav_advanced", &t.nav_advanced),
        ("profile_silent", &t.profile_silent),
        ("profile_balanced", &t.profile_balanced),
        ("profile_performance", &t.profile_performance),
        ("profile_custom", &t.profile_custom),
        ("max_fan", &t.max_fan),
        ("min_fan", &t.min_fan),
        ("turbo_boost", &t.turbo_boost),
        ("turbo_off", &t.turbo_off),
        ("turbo_efficient", &t.turbo_efficient),
        ("turbo_aggressive", &t.turbo_aggressive),
        ("refresh_rate", &t.refresh_rate),
        ("keyboard_light", &t.keyboard_light),
        ("apply", &t.apply),
        ("reset", &t.reset),
        ("dgpu_asleep", &t.dgpu_asleep),
        ("dgpu_awake", &t.dgpu_awake),
        ("mux_switch", &t.mux_switch),
        ("mux_reboot_note", &t.mux_reboot_note),
        ("mux_unsupported", &t.mux_unsupported),
        ("dgpu_wake_apps", &t.dgpu_wake_apps),
        ("dgpu_no_wake_apps", &t.dgpu_no_wake_apps),
        ("fan_curve_title", &t.fan_curve_title),
        ("fan_curve_hint", &t.fan_curve_hint),
        ("fan_curve_enable", &t.fan_curve_enable),
        ("battery_health", &t.battery_health),
        ("power_plan", &t.power_plan),
        ("ac_dc_auto", &t.ac_dc_auto),
        ("dc_60hz", &t.dc_60hz),
        ("dc_dim_kbd", &t.dc_dim_kbd),
        ("game_detect", &t.game_detect),
        ("omen_key", &t.omen_key),
        ("osd_enable", &t.osd_enable),
        ("theme_label", &t.theme_label),
        ("theme_system", &t.theme_system),
        ("theme_dark", &t.theme_dark),
        ("theme_light", &t.theme_light),
        ("language_label", &t.language_label),
        ("tray_temp_label", &t.tray_temp_label),
        ("startup_task", &t.startup_task),
        ("admin_notice", &t.admin_notice),
        ("hp_services_title", &t.hp_services_title),
        ("hp_services_stop", &t.hp_services_stop),
        ("hp_services_restore", &t.hp_services_restore),
        ("updates_title", &t.updates_title),
        ("updates_check", &t.updates_check),
        ("updates_banner", &t.updates_banner),
        ("diag_title", &t.diag_title),
        ("diag_save", &t.diag_save),
        ("advanced_lock_title", &t.advanced_lock_title),
        ("advanced_lock_body", &t.advanced_lock_body),
        ("advanced_unlock", &t.advanced_unlock),
        ("disclaimer_footer", &t.disclaimer_footer),
    ] {
        m.insert(k.to_string(), Value::String(v.clone()));
    }
    Value::Object(m)
}

fn curve_points_json(cfg: &AppConfig) -> Value {
    let pts = &cfg.profiles.get(cfg.active_profile).fan_curve;
    let defaults = [(45, 30), (60, 45), (75, 65), (85, 85), (92, 100)];
    let arr: Vec<Value> = (0..5)
        .map(|i| {
            let (t, s) = pts
                .get(i)
                .map(|p| (i32::from(p.temp_c), i32::from(p.speed_pct)))
                .unwrap_or(defaults[i]);
            json!([t, s])
        })
        .collect();
    Value::Array(arr)
}

fn rules_json(rules: &[AppProfileRule]) -> Value {
    Value::Array(
        rules
            .iter()
            .map(|r| {
                json!({
                    "exe_name": r.exe_name,
                    "profile_name": r.profile.as_str(),
                    "enabled": r.enabled,
                })
            })
            .collect(),
    )
}

fn detected_games_json(games: &[DetectedGame], rules: &[AppProfileRule]) -> Value {
    Value::Array(
        games
            .iter()
            .map(|g| {
                let added = rules
                    .iter()
                    .any(|r| r.exe_name.eq_ignore_ascii_case(&g.exe_name));
                json!({
                    "display_name": g.display_name,
                    "exe_name": g.exe_name,
                    "launcher": g.launcher,
                    "added": added,
                })
            })
            .collect(),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MiniPopupOutcome {
    Closed,
    OpenMainWindow,
}

fn sample_popup_telemetry(
    state: &Arc<Mutex<SharedAppState>>,
    gpu_mon: &IdleSafeGpuMonitor,
) -> Option<Value> {
    // Sample Battery IOCTL and NVML outside SharedAppState mutex to eliminate UI lock contention.
    let bat_opt = power::read_battery_telemetry().ok();
    let gpu = gpu_mon.sample_if_awake(false);

    let guard = state.lock().ok()?;
    let cpu_t = guard.wmi.get_cpu_temp();
    let cpu_temp_text = cpu_t
        .map(|c| format!("{c} °C"))
        .unwrap_or_else(|| "-- °C".into());

    let gpu_asleep = gpu.power_state.is_asleep();
    let (gpu_temp_num, gpu_temp_text) = if gpu_asleep {
        (0, "D3 Sleep".to_string())
    } else if let Some(t) = gpu.temp_c {
        (i32::from(t), format!("{t} °C"))
    } else {
        (0, "-- °C".to_string())
    };

    let fan_rpm_text = if let Ok(((l1, _), (r1, _))) = guard.wmi.get_fan_levels_and_rpms() {
        let max_l = guard.fan_engine.status().max_fan_level;
        format_fan_pct_rpm(l1, max_l, r1)
    } else {
        "0% (0 RPM)".into()
    };

    let battery_watt_text = if let Some(bat) = bat_opt {
        match (bat.charge_percent, bat.rate_watts) {
            (Some(pct), Some(w)) => format!("{pct}% ({w:+.1}W)"),
            (Some(pct), None) => format!("{pct}% ({:?})", bat.power_source),
            _ => format!("{:?}", bat.power_source),
        }
    } else {
        "AC".into()
    };

    let active_turbo = guard.effective_turbo(guard.config.active_profile);

    Some(json!({
        "active_profile": profile_to_idx(guard.config.active_profile),
        "max_fan_active": guard.fan_engine.is_max_fan_latched(),
        "min_fan_active": guard.fan_engine.is_min_fan_active(),
        "turbo_mode": turbo_to_idx(active_turbo),
        "cpu_temp_num": i32::from(cpu_t.unwrap_or(0)),
        "cpu_temp_text": cpu_temp_text,
        "gpu_asleep": gpu_asleep,
        "gpu_temp_num": gpu_temp_num,
        "gpu_temp_text": gpu_temp_text,
        "fan_rpm_text": fan_rpm_text,
        "battery_watt_text": battery_watt_text,
    }))
}

/// Zero-I/O popup state snapshot (<0.1ms) so opening the tray flyout never stutters.
fn build_popup_init_json(state: &Arc<Mutex<SharedAppState>>) -> Value {
    if let Ok(st) = state.lock() {
        let is_dark = resolve_is_dark(st.config.ui.theme);
        let tr = Translations::load_or_detect(st.config.ui.language.as_deref());
        json!({
            "is_dark": is_dark,
            "i18n": translations_json(&tr),
            "active_profile": profile_to_idx(st.config.active_profile),
            "max_fan_active": st.fan_engine.is_max_fan_latched(),
            "min_fan_active": st.fan_engine.is_min_fan_active(),
            "turbo_mode": turbo_to_idx(st.effective_turbo(st.config.active_profile)),
            "kbd_supported": st.keyboard_rgb.is_supported(),
            "kbd_light_on": st.kbd_light_on,
            "update_available": st.update_available,
            "hz_label": st.cached_hz_label,
        })
    } else {
        json!({ "is_dark": true, "hz_label": "144 Hz" })
    }
}

const POPUP_W: i32 = 360;
const POPUP_H: i32 = 492;
/// Keeps WebView2 strictly off the NVIDIA dGPU, eliminates disk cache bloat, stops silent background
/// Chromium networking/component updates, and caps extra renderer processes.
/// Must stay identical across all WebViews sharing `UI_WEB_CONTEXT`.
#[cfg(windows)]
const WEBVIEW_BROWSER_ARGS: &str = "--disable-gpu --disable-extensions --disable-background-networking --disable-sync --disable-component-update --disable-default-apps --disable-domain-reliability --disable-client-side-phishing-detection --disable-speech-api --no-first-run --disable-breakpad --disk-cache-size=1 --media-cache-size=1 --renderer-process-limit=1";

fn position_popup_window(window: &tao::window::Window) {
    #[cfg(windows)]
    {
        let scale = window.scale_factor().max(1.0);
        let outer = window.outer_size();
        let actual_w = if outer.width > 0 {
            outer.width as i32
        } else {
            (POPUP_W as f64 * scale).round() as i32
        };
        let actual_h = if outer.height > 0 {
            outer.height as i32
        } else {
            (POPUP_H as f64 * scale).round() as i32
        };
        if let Some((x, y)) = win_focus::compute_popup_position(actual_w, actual_h, scale) {
            window.set_outer_position(PhysicalPosition::new(x, y));
        }
    }
    #[cfg(not(windows))]
    let _ = window;
}

fn create_warm_popup(
    event_loop: &EventLoop<UiUserEvent>,
    web_context: &mut WebContext,
    is_dark: bool,
) -> Result<WarmPopup, String> {
    let window = WindowBuilder::new()
        .with_title("Omenway Quick Control")
        .with_inner_size(LogicalSize::new(POPUP_W as f64, POPUP_H as f64))
        .with_decorations(false)
        .with_resizable(false)
        .with_always_on_top(true)
        .with_visible(false)
        .build(event_loop)
        .map_err(|e| format!("MiniPopup WindowBuilder: {e}"))?;

    #[cfg(windows)]
    let hwnd = {
        let h = window.hwnd();
        win_focus::make_tool_window(h);
        win_focus::apply_fluent_dwm(h, is_dark);
        position_popup_window(&window);
        h
    };
    #[cfg(not(windows))]
    let hwnd = 0isize;

    let ipc_proxy = event_loop.create_proxy();
    let bg_rgba = if is_dark { (24, 25, 31, 255) } else { (243, 244, 248, 255) };

    let builder = WebViewBuilder::with_web_context(web_context)
        .with_html(cached_popup_html())
        .with_background_color(bg_rgba)
        .with_ipc_handler(move |req| {
            let session = ACTIVE_UI_SESSION.load(Ordering::SeqCst);
            let _ = ipc_proxy.send_event(UiUserEvent::Ipc {
                session,
                body: req.body().clone(),
            });
        });
    #[cfg(windows)]
    let builder = builder
        .with_additional_browser_args(WEBVIEW_BROWSER_ARGS)
        .with_browser_accelerator_keys(false);

    let webview = builder
        .build(&window)
        .map_err(|e| format!("MiniPopup WebViewBuilder: {e}"))?;

    Ok(WarmPopup {
        window,
        webview,
        hwnd,
        ready: false,
        is_dark,
    })
}

/// Pre-warms the hidden `MiniPopup` WebView2 surface once on startup so the very first tray click
/// opens instantaneously (<16ms) with smooth animation.
fn warmup_mini_popup(state: Arc<Mutex<SharedAppState>>) -> Result<(), String> {
    let already_warm = UI_WARM_POPUP.with(|slot| slot.borrow().is_some());
    if already_warm || is_mini_popup_open() || is_main_window_open() {
        return Ok(());
    }

    let (is_dark, webview_dir) = state
        .lock()
        .map(|st| {
            (
                resolve_is_dark(st.config.ui.theme),
                st.store.data_dir.join("webview2"),
            )
        })
        .unwrap_or_else(|_| (true, std::env::temp_dir().join("omenway-wv2")));
    let _ = std::fs::create_dir_all(&webview_dir);

    let session = NEXT_UI_SESSION.fetch_add(1, Ordering::SeqCst);
    ACTIVE_UI_SESSION.store(session, Ordering::SeqCst);

    with_event_loop_and_context(webview_dir, |event_loop, web_context| -> Result<(), String> {
        let mut popup = create_warm_popup(event_loop, web_context, is_dark)?;
        let proxy = event_loop.create_proxy();
        let stop_timer = Arc::new(AtomicBool::new(false));
        {
            let p = proxy.clone();
            let stop = Arc::clone(&stop_timer);
            let _ = std::thread::Builder::new()
                .name("omenway-popup-warmup".into())
                .spawn(move || {
                    for _ in 0..40 {
                        std::thread::sleep(Duration::from_millis(50));
                        if stop.load(Ordering::SeqCst) {
                            return;
                        }
                    }
                    if !stop.load(Ordering::SeqCst) {
                        let _ = p.send_event(UiUserEvent::CloseWindow { session });
                    }
                });
        }

        event_loop.run_return(|event, _, control_flow| {
            *control_flow = ControlFlow::Wait;
            match event {
                Event::UserEvent(UiUserEvent::CloseWindow { session: s }) if s == session => {
                    *control_flow = ControlFlow::Exit;
                }
                Event::UserEvent(UiUserEvent::Ipc { session: s, body }) if s == session => {
                    if let Ok(msg) = serde_json::from_str::<Value>(&body) {
                        if msg.get("type").and_then(|v| v.as_str()) == Some("ready") {
                            let init_val = build_popup_init_json(&state);
                            let _ = popup.webview.evaluate_script(&format!(
                                "window.__omenwayPopup && window.__omenwayPopup.init({init_val});"
                            ));
                            popup.ready = true;
                            *control_flow = ControlFlow::Exit;
                        }
                    }
                }
                _ => {}
            }
        });

        stop_timer.store(true, Ordering::SeqCst);
        ACTIVE_UI_SESSION.store(0, Ordering::SeqCst);
        // Hide only the host Win32 window while keeping the WebView2 surface warm so the next
        // open paints instantaneously with zero white flash, zero blank frames, and smooth fly-in.
        popup.window.set_visible(false);
        UI_WARM_POPUP.with(|slot| {
            *slot.borrow_mut() = Some(popup);
        });
        Ok(())
    })
}

/// Shows the persistent warm Windows 11 Fluent WebView2 `MiniPopup` flyout in <16ms,
/// runs 1 Hz telemetry ONLY while visible, and hides cleanly (0% idle CPU) on dismiss.
pub fn run_mini_popup(
    state: Arc<Mutex<SharedAppState>>,
    tray: TrayController,
) -> Result<MiniPopupOutcome, String> {
    MINI_POPUP_OPEN_MAIN_REQ.store(false, Ordering::SeqCst);
    MINI_POPUP_OPEN.store(true, Ordering::SeqCst);

    let (is_dark, webview_dir, gpu_mon) = state
        .lock()
        .map(|st| {
            (
                resolve_is_dark(st.config.ui.theme),
                st.store.data_dir.join("webview2"),
                Arc::clone(&st.gpu_monitor),
            )
        })
        .unwrap_or_else(|_| {
            (
                true,
                std::env::temp_dir().join("omenway-wv2"),
                Arc::new(IdleSafeGpuMonitor::new()),
            )
        });
    let _ = std::fs::create_dir_all(&webview_dir);

    let session = NEXT_UI_SESSION.fetch_add(1, Ordering::SeqCst);
    ACTIVE_UI_SESSION.store(session, Ordering::SeqCst);

    let result = with_event_loop_and_context(webview_dir, |event_loop, web_context| -> Result<MiniPopupOutcome, String> {
        let proxy = event_loop.create_proxy();
        if let Ok(mut slot) = ACTIVE_UI_PROXY.lock() {
            *slot = Some(proxy.clone());
        }

        // If a double-click requested MainWindow upgrade while this popup was starting, hand off immediately.
        if MINI_POPUP_OPEN_MAIN_REQ.swap(false, Ordering::SeqCst) {
            if let Ok(mut slot) = ACTIVE_UI_PROXY.lock() {
                *slot = None;
            }
            ACTIVE_UI_SESSION.store(0, Ordering::SeqCst);
            return Ok(MiniPopupOutcome::OpenMainWindow);
        }

        let mut popup = match UI_WARM_POPUP.with(|slot| slot.borrow_mut().take()) {
            Some(p) => p,
            None => create_warm_popup(event_loop, web_context, is_dark)?,
        };

        let hwnd = popup.hwnd;
        #[cfg(windows)]
        {
            if popup.is_dark != is_dark {
                win_focus::apply_fluent_dwm(hwnd, is_dark);
                popup.is_dark = is_dark;
            }
            position_popup_window(&popup.window);
        }

        let stop_bg = Arc::new(AtomicBool::new(false));
        let revealed = Arc::new(AtomicBool::new(false));
        let init_done = Arc::new(AtomicBool::new(popup.ready));
        let revealed_at_slot: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));

        // Fast path: warm popup surface is already rendered & dark-brushed — reveal immediately
        // (<8ms) then fire onShow so the 155ms CSS fly-in plays smoothly from frame 0.
        if popup.ready {
            revealed.store(true, Ordering::SeqCst);
            if let Ok(mut g) = revealed_at_slot.lock() {
                *g = Some(Instant::now());
            }
            let _ = popup.webview.set_visible(true);
            popup.window.set_visible(true);
            #[cfg(windows)]
            win_focus::bring_hwnd_to_front(hwnd, false);
            let init_val = build_popup_init_json(&state);
            let _ = popup.webview.evaluate_script(&format!(
                "window.__omenwayPopup && window.__omenwayPopup.onShow({init_val});"
            ));
        } else {
            // Cold-start safety fallback reveal (1500ms) so empty white frame is never flashed
            let rev = Arc::clone(&revealed);
            let p = proxy.clone();
            let stop = Arc::clone(&stop_bg);
            let _ = std::thread::Builder::new()
                .name("omenway-popup-reveal".into())
                .spawn(move || {
                    for _ in 0..30 {
                        std::thread::sleep(Duration::from_millis(50));
                        if stop.load(Ordering::SeqCst) || rev.load(Ordering::SeqCst) {
                            return;
                        }
                    }
                    if !stop.load(Ordering::SeqCst) && !rev.load(Ordering::SeqCst) {
                        let _ = p.send_event(UiUserEvent::ShowWindow { session });
                    }
                });
        }

        // Lightweight focus-loss watcher + immediate first async telemetry + 1 Hz live telemetry
        {
            let stop = Arc::clone(&stop_bg);
            let rev = Arc::clone(&revealed);
            let rev_at = Arc::clone(&revealed_at_slot);
            let p = proxy.clone();
            let st_t = Arc::clone(&state);
            let gpu_t = Arc::clone(&gpu_mon);
            #[cfg(windows)]
            let initial_fg = win_focus::foreground_hwnd_raw();
            let _ = std::thread::Builder::new()
                .name("omenway-popup-loop".into())
                .spawn(move || {
                    let mut had_fg = false;
                    let mut last_tele = Instant::now() - Duration::from_secs(2);
                    while !stop.load(Ordering::SeqCst) {
                        if rev.load(Ordering::SeqCst) {
                            let elapsed = rev_at
                                .lock()
                                .ok()
                                .and_then(|g| *g)
                                .map(|t| t.elapsed())
                                .unwrap_or(Duration::ZERO);
                            #[cfg(windows)]
                            {
                                let own_fg = win_focus::is_hwnd_or_own_foreground(hwnd);
                                if own_fg {
                                    had_fg = true;
                                } else {
                                    let cur_fg = win_focus::foreground_hwnd_raw();
                                    let lost_after_focus = had_fg
                                        && elapsed >= Duration::from_millis(260)
                                        && !tray::recent_tray_click_within(400);
                                    let clicked_elsewhere_without_focus = !had_fg
                                        && elapsed >= Duration::from_millis(650)
                                        && cur_fg != 0
                                        && cur_fg != initial_fg
                                        && !tray::recent_tray_click_within(400);
                                    if lost_after_focus || clicked_elsewhere_without_focus {
                                        let _ = p.send_event(UiUserEvent::CloseWindow { session });
                                        break;
                                    }
                                }
                            }
                            if last_tele.elapsed() >= Duration::from_secs(1) {
                                last_tele = Instant::now();
                                if let Some(val) = sample_popup_telemetry(&st_t, &gpu_t) {
                                    let _ = p.send_event(UiUserEvent::EvalJs {
                                        session,
                                        script: format!(
                                            "window.__omenwayPopup && window.__omenwayPopup.telemetry({val});"
                                        ),
                                    });
                                }
                            }
                        }
                        std::thread::sleep(Duration::from_millis(90));
                    }
                });
        }

        let mut outcome = MiniPopupOutcome::Closed;
        event_loop.run_return(|event, _, control_flow| {
            *control_flow = ControlFlow::Wait;
            match event {
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    ..
                } => {
                    *control_flow = ControlFlow::Exit;
                }
                Event::WindowEvent {
                    event: WindowEvent::Focused(false),
                    ..
                } => {
                    if revealed.load(Ordering::SeqCst) {
                        let elapsed = revealed_at_slot
                            .lock()
                            .ok()
                            .and_then(|g| *g)
                            .map(|t| t.elapsed())
                            .unwrap_or(Duration::ZERO);
                        #[cfg(windows)]
                        if elapsed >= Duration::from_millis(260)
                            && !tray::recent_tray_click_within(400)
                            && !win_focus::is_hwnd_or_own_foreground(hwnd)
                        {
                            *control_flow = ControlFlow::Exit;
                        }
                    }
                }
                Event::UserEvent(UiUserEvent::CloseWindow { session: s }) if s == session => {
                    *control_flow = ControlFlow::Exit;
                }
                Event::UserEvent(UiUserEvent::UpgradeMiniToMain { session: s }) if s == session => {
                    outcome = MiniPopupOutcome::OpenMainWindow;
                    *control_flow = ControlFlow::Exit;
                }
                Event::UserEvent(UiUserEvent::ShowWindow { session: s }) if s == session => {
                    if !revealed.swap(true, Ordering::SeqCst) {
                        if let Ok(mut g) = revealed_at_slot.lock() {
                            *g = Some(Instant::now());
                        }
                        position_popup_window(&popup.window);
                        let _ = popup.webview.set_visible(true);
                        popup.window.set_visible(true);
                        #[cfg(windows)]
                        win_focus::bring_hwnd_to_front(hwnd, false);
                    }
                }
                Event::UserEvent(UiUserEvent::EvalJs { session: s, script }) if s == session => {
                    let _ = popup.webview.evaluate_script(&script);
                }
                Event::UserEvent(UiUserEvent::Ipc { session: s, body }) if s == session => {
                    let Ok(msg) = serde_json::from_str::<Value>(&body) else {
                        return;
                    };
                    let kind = msg.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    match kind {
                        "ready" => {
                            popup.ready = true;
                            if !init_done.swap(true, Ordering::SeqCst) {
                                let init_val = build_popup_init_json(&state);
                                let _ = popup.webview.evaluate_script(&format!(
                                    "window.__omenwayPopup && window.__omenwayPopup.onShow({init_val});"
                                ));
                            }
                            if !revealed.swap(true, Ordering::SeqCst) {
                                if let Ok(mut g) = revealed_at_slot.lock() {
                                    *g = Some(Instant::now());
                                }
                                position_popup_window(&popup.window);
                                let _ = popup.webview.set_visible(true);
                                popup.window.set_visible(true);
                                #[cfg(windows)]
                                win_focus::bring_hwnd_to_front(hwnd, false);
                            }
                        }
                        "select_profile" => {
                            let idx = msg.get("idx").and_then(|v| v.as_i64()).unwrap_or(1) as i32;
                            if let Ok(mut guard) = state.lock() {
                                let p = idx_to_profile(idx);
                                let _ = guard.apply_profile(p);
                                tray.update_icon(
                                    guard.tray_state_cached(),
                                    &format!("Omenway — {}", p.as_str()),
                                );
                                let active_turbo = guard.effective_turbo(guard.config.active_profile);
                                let sync_payload = json!({
                                    "active_profile": profile_to_idx(guard.config.active_profile),
                                    "max_fan_active": guard.fan_engine.is_max_fan_latched(),
                                    "min_fan_active": guard.fan_engine.is_min_fan_active(),
                                    "turbo_mode": turbo_to_idx(active_turbo),
                                });
                                let _ = popup.webview.evaluate_script(&format!(
                                    "window.__omenwayPopup && window.__omenwayPopup.syncState({sync_payload});"
                                ));
                            }
                        }
                        "toggle_max_fan" => {
                            let enabled = msg.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
                            if let Ok(mut guard) = state.lock() {
                                let _ = guard.toggle_max_fan(enabled);
                                tray.update_icon(guard.tray_state_cached(), "Omenway");
                                let sync_payload = json!({
                                    "max_fan_active": guard.fan_engine.is_max_fan_latched(),
                                    "min_fan_active": guard.fan_engine.is_min_fan_active(),
                                });
                                let _ = popup.webview.evaluate_script(&format!(
                                    "window.__omenwayPopup && window.__omenwayPopup.syncState({sync_payload});"
                                ));
                            }
                        }
                        "toggle_min_fan" => {
                            let enabled = msg.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
                            if let Ok(mut guard) = state.lock() {
                                let _ = guard.toggle_min_fan(enabled);
                                tray.update_icon(guard.tray_state_cached(), "Omenway");
                                let sync_payload = json!({
                                    "max_fan_active": guard.fan_engine.is_max_fan_latched(),
                                    "min_fan_active": guard.fan_engine.is_min_fan_active(),
                                });
                                let _ = popup.webview.evaluate_script(&format!(
                                    "window.__omenwayPopup && window.__omenwayPopup.syncState({sync_payload});"
                                ));
                            }
                        }
                        "cycle_turbo" => {
                            if let Ok(mut guard) = state.lock() {
                                let cur = guard.effective_turbo(guard.config.active_profile);
                                let next = match cur {
                                    TurboBoostMode::Disabled => TurboBoostMode::Efficient,
                                    TurboBoostMode::Efficient => TurboBoostMode::Aggressive,
                                    TurboBoostMode::Aggressive => TurboBoostMode::Disabled,
                                };
                                let actual = if guard.apply_turbo(next).is_ok() { next } else { cur };
                                let idx = turbo_to_idx(actual);
                                let _ = popup.webview.evaluate_script(&format!(
                                    "window.__omenwayPopup && window.__omenwayPopup.setTurbo({idx});"
                                ));
                            }
                        }
                        "toggle_refresh_rate" => {
                            if let Ok(info) = gpu_display::toggle_panel_refresh_rate() {
                                let hz_str = format!("{} Hz", info.current_hz);
                                if let Ok(mut guard) = state.lock() {
                                    guard.cached_hz_label = hz_str.clone();
                                }
                                let lbl = json!(hz_str);
                                let _ = popup.webview.evaluate_script(&format!(
                                    "window.__omenwayPopup && window.__omenwayPopup.setHz({lbl});"
                                ));
                            }
                        }
                        "toggle_kbd_light" => {
                            let on = msg.get("on").and_then(|v| v.as_bool()).unwrap_or(true);
                            if let Ok(mut guard) = state.lock() {
                                let s = &mut *guard;
                                if s.keyboard_rgb.set_enabled(&s.wmi, on).is_ok() {
                                    s.kbd_light_on = on;
                                    s.config.keyboard.enabled = on;
                                    let _ = s.store.save(&s.config);
                                }
                            }
                        }
                        "open_main_window" => {
                            outcome = MiniPopupOutcome::OpenMainWindow;
                            *control_flow = ControlFlow::Exit;
                        }
                        "close_popup" => {
                            *control_flow = ControlFlow::Exit;
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        });

        stop_bg.store(true, Ordering::SeqCst);
        ACTIVE_UI_SESSION.store(0, Ordering::SeqCst);
        if let Ok(mut slot) = ACTIVE_UI_PROXY.lock() {
            *slot = None;
        }
        // Keep the warm WebView2 surface alive & hidden via host window only (0% idle CPU since
        // popup.js has no idle timers; do NOT trim working set here so reopens avoid page-fault stutter).
        popup.window.set_visible(false);
        UI_WARM_POPUP.with(|slot| {
            *slot.borrow_mut() = Some(popup);
        });

        if MINI_POPUP_OPEN_MAIN_REQ.swap(false, Ordering::SeqCst) {
            outcome = MiniPopupOutcome::OpenMainWindow;
        }
        Ok(outcome)
    });

    MINI_POPUP_OPEN.store(false, Ordering::SeqCst);
    result
}

fn build_main_init_json(state: &Arc<Mutex<SharedAppState>>) -> Value {
    let (panel_summary, current_hz, low_hz, max_hz) = gpu_display::query_primary_panel()
        .map(|p| {
            (
                format!("{}x{} @ {} Hz", p.width, p.height, p.current_hz),
                p.current_hz as i32,
                p.low_preset_hz() as i32,
                p.max_hz() as i32,
            )
        })
        .unwrap_or_else(|_| ("1920x1080 @ 144 Hz".into(), 144, 60, 144));

    let active_power_plan_name = power::list_power_schemes()
        .ok()
        .and_then(|list| list.into_iter().find(|s| s.active))
        .map(|s| s.name)
        .unwrap_or_else(|| "Balanced".into());

    let Ok(st) = state.lock() else {
        return json!({});
    };
    let is_dark = resolve_is_dark(st.config.ui.theme);
    let tr = Translations::load_or_detect(st.config.ui.language.as_deref());
    let id = st.wmi.identity();
    let caps = st.wmi.capabilities();
    let short_name = if id.model.to_ascii_uppercase().contains("VICTUS") {
        "VICTUS Laptop".to_string()
    } else if id.model.to_ascii_uppercase().contains("OMEN") {
        "OMEN Laptop".to_string()
    } else {
        id.model.clone()
    };
    let pcfg = st.config.profiles.get(st.config.active_profile);
    let lang_idx = SUPPORTED_LANGUAGES
        .iter()
        .position(|&(c, _)| c == tr.code)
        .unwrap_or(0) as i32;

    let mux_mode = match st.wmi.get_gpu_mode().ok().flatten() {
        Some(GpuMode::Discrete) => 1,
        Some(GpuMode::Hybrid | GpuMode::Optimus) => 0,
        None => i32::from(st.config.last_mux_mode.unwrap_or(0)),
    };

    let auto_val = json!({
        "ac_dc": st.config.automation.ac_dc_auto_switch,
        "dc_60hz": st.config.automation.dc_switch_to_60hz,
        "dc_kbd": st.config.automation.dc_dim_keyboard,
        "game_detect": st.config.automation.auto_game_detect,
        "omen_key": st.config.automation.omen_key_enabled,
        "osd": st.config.automation.osd_enabled,
    });
    let adv_val = json!({
        "unlocked": st.config.advanced.disclaimer_accepted,
        "fs": i32::from(st.config.advanced.failsafe_temp_c),
        "hu": i32::from(st.config.advanced.hysteresis_up_c),
        "hd": i32::from(st.config.advanced.hysteresis_down_c),
        "delay": i32::from(st.config.advanced.response_delay_secs),
        "wd": i32::from(st.config.advanced.watchdog_interval_secs),
        "max": i32::from(st.config.advanced.max_fan_level_override.unwrap_or(caps.max_fan_level)),
    });

    json!({
        "is_dark": is_dark,
        "i18n": translations_json(&tr),
        "device_short_name": short_name,
        "hardware_summary": format!("{} ({})", id.model, id.board_id),
        "app_version": format!("v{}", env!("CARGO_PKG_VERSION")),
        "wmi_available": caps.wmi_available,
        "mux_supported": caps.mux_backend != MuxBackend::None,
        "mux_mode": mux_mode,
        "kbd_supported": st.keyboard_rgb.is_supported(),
        "kbd_four_zone": st.keyboard_rgb.backend() == ActiveRgbBackend::WmiFourZone,
        "kbd_enabled": st.kbd_light_on,
        "kbd_brightness": st.config.keyboard.brightness_pct,
        "kbd_effect": st.config.keyboard.effect,
        "kbd_zone_colors": st.config.keyboard.zone_colors,
        "active_profile": profile_to_idx(st.config.active_profile),
        "turbo_mode": turbo_to_idx(st.effective_turbo(st.config.active_profile)),
        "max_fan_active": st.fan_engine.is_max_fan_latched(),
        "min_fan_active": st.fan_engine.is_min_fan_active(),
        "curve_active": st.fan_engine.is_curve_active(),
        "profile_curve_enabled": pcfg.custom_curve_enabled,
        "fan_curve": curve_points_json(&st.config),
        "max_rpm_est": i32::from(st.fan_engine.status().max_fan_level) * 100,
        "panel_summary": panel_summary,
        "current_hz": current_hz,
        "low_hz": low_hz,
        "max_hz": max_hz,
        "active_power_plan_name": active_power_plan_name,
        "update_available": st.update_available,
        "update_version": st.update_version,
        "hp_services_status": st.hp_services_summary,
        "auto": auto_val,
        "app_rules": rules_json(&st.config.automation.app_rules),
        "detected_games": detected_games_json(&st.detected_games, &st.config.automation.app_rules),
        "games_scanning": !st.games_scanned_once,
        "theme_mode": match st.config.ui.theme {
            ThemeMode::System => 0,
            ThemeMode::Dark => 1,
            ThemeMode::Light => 2,
        },
        "lang_index": lang_idx,
        "tray_temp_mode": match st.config.ui.tray_live_temp {
            TrayTempSource::Off => 0,
            TrayTempSource::Cpu => 1,
            TrayTempSource::Gpu => 2,
        },
        "startup_task_enabled": st.startup_task_enabled,
        "adv": adv_val,
    })
}

fn sample_main_telemetry(
    state: &Arc<Mutex<SharedAppState>>,
    gpu_mon: &IdleSafeGpuMonitor,
    sys_mon: &mut SystemUsageMonitor,
    bat_cache: &mut Option<(Instant, power::BatteryTelemetry)>,
    active_tab: u8,
    sent_icons: &mut HashSet<String>,
) -> Option<Value> {
    // Sample CPU/RAM, Battery IOCTL (cached 2s on Overview only), and NVML outside SharedAppState
    // mutex so UI clicks never block behind hardware polling.
    let (cpu_pct_f, used_gb, total_gb) = sys_mon.sample();
    let need_bat_refresh = match bat_cache {
        None => true,
        Some((ts, _)) => active_tab == 0 && ts.elapsed() >= Duration::from_secs(2),
    };
    if need_bat_refresh {
        if let Ok(b) = power::read_battery_telemetry() {
            *bat_cache = Some((Instant::now(), b));
        }
    }
    let bat_opt = bat_cache.as_ref().map(|(_, b)| b.clone());

    let include_procs = active_tab == 0 || active_tab == 2;
    let gpu = gpu_mon.sample_if_awake(include_procs);

    let guard = state.lock().ok()?;
    let cpu_pct = cpu_pct_f.round().clamp(0.0, 100.0) as i32;
    let ram_pct = if total_gb > 0.01 {
        ((used_gb / total_gb) * 100.0).round().clamp(0.0, 100.0) as i32
    } else {
        0
    };

    let cpu_t = guard.wmi.get_cpu_temp();
    let cpu_detail = cpu_t
        .map(|c| format!("{c}°C"))
        .unwrap_or_else(|| "--°C".into());

    let gpu_asleep = gpu.power_state.is_asleep();
    let (gpu_pct, gpu_temp_num, gpu_value, gpu_detail) = if gpu_asleep {
        (0, 0, "D3".to_string(), "D3".to_string())
    } else {
        let u = i32::from(gpu.utilization_pct.unwrap_or(0));
        let gt = i32::from(gpu.temp_c.unwrap_or(0));
        let load = gpu
            .utilization_pct
            .map(|x| format!("{x}%"))
            .unwrap_or_else(|| "D0".into());
        let temp = gpu
            .temp_c
            .map(|x| format!("{x}°C"))
            .unwrap_or_else(|| "--°C".into());
        (u, gt, load, temp)
    };

    let fan_status = guard.fan_engine.status();
    let max_l = fan_status.max_fan_level;
    let trigger_t = omenway::hw::fan_engine::trigger_temperature(cpu_t, gpu.temp_c).unwrap_or(45);

    let (fan_rpm_hero, fan1_pct, fan2_pct, fan1_text, fan2_text, live_fan_pct, live_fan_rpm) =
        if let Ok(((l1, l2), (r1, r2))) = guard.wmi.get_fan_levels_and_rpms() {
            let hero = r1.max(r2);
            let p1 = i32::from(wmi_level_to_percent(l1, max_l));
            let p2 = i32::from(wmi_level_to_percent(l2, max_l));
            (
                format!("{hero} RPM"),
                p1,
                p2,
                format_fan_pct_rpm(l1, max_l, r1),
                format_fan_pct_rpm(l2, max_l, r2),
                p1,
                i32::from(r1),
            )
        } else {
            (
                "0 RPM".into(),
                0,
                0,
                "0% (0 RPM)".into(),
                "0% (0 RPM)".into(),
                0,
                0,
            )
        };

    let (bat_pct, battery_value, power_source_label, battery_detail) =
        if let Some(bat) = bat_opt {
            let bp = i32::from(bat.charge_percent.unwrap_or(100));
            let bv = bat
                .charge_percent
                .map(|p| format!("{p}%"))
                .unwrap_or_else(|| "AC".into());
            let src = match bat.power_source {
                PowerSource::Ac => {
                    if bat.charging {
                        "Charging"
                    } else {
                        "AC"
                    }
                }
                PowerSource::Battery => "Battery",
                PowerSource::Unknown => "Power",
            };
            let wear = bat
                .wear_level_pct
                .map(|v| format!("Wear {:.1}%", v))
                .unwrap_or_default();
            let watt = bat
                .rate_watts
                .map(|v| format!("{v:+.1}W"))
                .unwrap_or_else(|| format!("{:?}", bat.power_source));
            let detail = if wear.is_empty() {
                watt
            } else {
                format!("{watt}  •  {wear}")
            };
            (bp, bv, src.to_string(), detail)
        } else {
            (100, "AC".into(), "AC".into(), "AC".into())
        };

    let active_turbo = guard.effective_turbo(guard.config.active_profile);
    let pcfg = guard.config.profiles.get(guard.config.active_profile);

    let mut payload = json!({
        "active_profile": profile_to_idx(guard.config.active_profile),
        "turbo_mode": turbo_to_idx(active_turbo),
        "max_fan_active": guard.fan_engine.is_max_fan_latched(),
        "min_fan_active": guard.fan_engine.is_min_fan_active(),
        "curve_active": guard.fan_engine.is_curve_active(),
        "profile_curve_enabled": pcfg.custom_curve_enabled,
        "fan_curve": curve_points_json(&guard.config),
        "cpu_pct": cpu_pct,
        "cpu_value": format!("{cpu_pct}%"),
        "cpu_temp_num": i32::from(cpu_t.unwrap_or(0)),
        "cpu_detail": cpu_detail,
        "ram_pct": ram_pct,
        "ram_value": format!("{ram_pct}%"),
        "ram_detail": format!("{used_gb:.1} / {total_gb:.1} GB"),
        "gpu_asleep": gpu_asleep,
        "gpu_pct": gpu_pct,
        "gpu_temp_num": gpu_temp_num,
        "gpu_value": gpu_value,
        "gpu_detail": gpu_detail,
        "live_temp_c": i32::from(trigger_t),
        "live_fan_pct": live_fan_pct,
        "live_fan_rpm": live_fan_rpm,
        "failsafe_active": fan_status.failsafe_active,
        "fan_rpm_hero": fan_rpm_hero,
        "fan1_pct": fan1_pct,
        "fan2_pct": fan2_pct,
        "fan1_text": fan1_text,
        "fan2_text": fan2_text,
        "bat_pct": bat_pct,
        "battery_value": battery_value,
        "power_source_label": power_source_label,
        "battery_detail": battery_detail,
    });

    if include_procs {
        let apps: Vec<Value> = gpu
            .waking_processes
            .iter()
            .map(|p| {
                // Send each executable's base64 PNG icon only ONCE per MainWindow session (cuts IPC ~45x!)
                let icon_field = match &p.icon_data_uri {
                    Some(uri) if sent_icons.insert(p.exe_name.clone()) => Value::String(uri.clone()),
                    _ => Value::Null,
                };
                json!({
                    "exe_name": p.exe_name,
                    "pid": p.pid,
                    "vram_mb": p.vram_mb,
                    "icon": icon_field,
                })
            })
            .collect();
        payload["wake_apps"] = Value::Array(apps);
    }

    Some(payload)
}

/// Instantiates the Windows 11 Fluent WebView2 `MainWindow` on demand, runs 1 Hz telemetry
/// ONLY while open, and drops the entire WebView2 + Window from memory when closed.
fn run_main_window_arc(
    state: Arc<Mutex<SharedAppState>>,
    tray: TrayController,
    diag_builder: Arc<dyn Fn(&ConfigStore) -> String + Send + Sync>,
    hp_stop_fn: Arc<dyn Fn() -> String + Send + Sync>,
    hp_restore_fn: Arc<dyn Fn() -> String + Send + Sync>,
    request_quit: Arc<dyn Fn() + Send + Sync>,
) -> Result<(), String> {
    MAIN_WINDOW_OPEN.store(true, Ordering::SeqCst);
    MAIN_WINDOW_HWND.store(0, Ordering::SeqCst);

    let (is_dark, webview_dir, gpu_mon) = state
        .lock()
        .map(|st| {
            (
                resolve_is_dark(st.config.ui.theme),
                st.store.data_dir.join("webview2"),
                Arc::clone(&st.gpu_monitor),
            )
        })
        .unwrap_or_else(|_| {
            (
                true,
                std::env::temp_dir().join("omenway-wv2"),
                Arc::new(IdleSafeGpuMonitor::new()),
            )
        });
    let _ = std::fs::create_dir_all(&webview_dir);

    let session = NEXT_UI_SESSION.fetch_add(1, Ordering::SeqCst);
    ACTIVE_UI_SESSION.store(session, Ordering::SeqCst);

    let result = with_event_loop_and_context(webview_dir, |event_loop, web_context| -> Result<(), String> {
        let proxy = event_loop.create_proxy();
        if let Ok(mut slot) = ACTIVE_UI_PROXY.lock() {
            *slot = Some(proxy.clone());
        }

        // Always use the signature Balanced emerald-cyan Omenway brand icon for taskbar & titlebar
        let brand_rgba = tray::render_brand_icon_rgba(64, TrayIconState::default());
        let tao_icon = Icon::from_rgba(brand_rgba, 64, 64).ok();

        let window = WindowBuilder::new()
            .with_title("Omenway")
            .with_window_icon(tao_icon)
            .with_inner_size(LogicalSize::new(1180.0, 740.0))
            .with_min_inner_size(LogicalSize::new(820.0, 540.0))
            .with_resizable(true)
            .with_visible(false)
            .build(event_loop)
            .map_err(|e| format!("MainWindow WindowBuilder: {e}"))?;

        #[cfg(windows)]
        let hwnd = {
            let h = window.hwnd();
            MAIN_WINDOW_HWND.store(h, Ordering::SeqCst);
            let scale = window.scale_factor().max(1.0);
            if let Some((x, y)) = win_focus::compute_centered_position(1180, 740, scale) {
                window.set_outer_position(PhysicalPosition::new(x, y));
            }
            win_focus::ensure_resizable_maximizable(h);
            win_focus::apply_fluent_dwm(h, is_dark);
            let bgra = tray::render_tray_icon_bgra(TrayIconState::default());
            if let Some(hicon) = tray::create_hicon_raw(&bgra) {
                let prev = MAIN_WINDOW_HICON.swap(hicon, Ordering::SeqCst);
                win_focus::set_window_icon_raw(h, hicon);
                win_focus::destroy_hicon_raw(prev);
            }
            h
        };
        #[cfg(not(windows))]
        let hwnd = 0isize;

        let ipc_proxy = proxy.clone();
        let bg_rgba = if is_dark { (24, 25, 31, 255) } else { (243, 244, 248, 255) };

        let builder = WebViewBuilder::with_web_context(web_context)
            .with_html(cached_main_html())
            .with_background_color(bg_rgba)
            .with_ipc_handler(move |req| {
                let _ = ipc_proxy.send_event(UiUserEvent::Ipc {
                    session,
                    body: req.body().clone(),
                });
            });
        #[cfg(windows)]
        let builder = builder
            .with_additional_browser_args(WEBVIEW_BROWSER_ARGS)
            .with_browser_accelerator_keys(false);

        let webview = builder
            .build(&window)
            .map_err(|e| format!("MainWindow WebViewBuilder: {e}"))?;

        let stop_bg = Arc::new(AtomicBool::new(false));
        let revealed = Arc::new(AtomicBool::new(false));
        let init_done = Arc::new(AtomicBool::new(false));
        let active_tab = Arc::new(AtomicU8::new(0));

        // Safety fallback reveal (1500ms) so cold WebView2 startup never flashes a white blank window
        {
            let rev = Arc::clone(&revealed);
            let p = proxy.clone();
            let stop = Arc::clone(&stop_bg);
            let _ = std::thread::Builder::new()
                .name("omenway-main-reveal".into())
                .spawn(move || {
                    for _ in 0..30 {
                        std::thread::sleep(Duration::from_millis(50));
                        if stop.load(Ordering::SeqCst) || rev.load(Ordering::SeqCst) {
                            return;
                        }
                    }
                    if !stop.load(Ordering::SeqCst) && !rev.load(Ordering::SeqCst) {
                        let _ = p.send_event(UiUserEvent::ShowWindow { session });
                    }
                });
        }

        // Tab-Aware Live Telemetry Thread (1 Hz on Overview/Fan/GPU tabs, 3 Hz-slowdown on static tabs)
        {
            let stop = Arc::clone(&stop_bg);
            let rev = Arc::clone(&revealed);
            let p = proxy.clone();
            let st_t = Arc::clone(&state);
            let gpu_t = Arc::clone(&gpu_mon);
            let tab_ref = Arc::clone(&active_tab);
            let _ = std::thread::Builder::new()
                .name("omenway-main-tele".into())
                .spawn(move || {
                    let mut sys_mon = SystemUsageMonitor::new();
                    let mut bat_cache: Option<(Instant, power::BatteryTelemetry)> = None;
                    let mut sent_icons: HashSet<String> = HashSet::with_capacity(32);
                    let mut first_sent = false;
                    let mut prev_tab = tab_ref.load(Ordering::SeqCst);
                    while !stop.load(Ordering::SeqCst) {
                        if rev.load(Ordering::SeqCst) {
                            let tab = tab_ref.load(Ordering::SeqCst);
                            prev_tab = tab;
                            if let Some(val) = sample_main_telemetry(
                                &st_t,
                                &gpu_t,
                                &mut sys_mon,
                                &mut bat_cache,
                                tab,
                                &mut sent_icons,
                            ) {
                                let _ = p.send_event(UiUserEvent::EvalJs {
                                    session,
                                    script: format!(
                                        "window.__omenway && window.__omenway.telemetry({val});"
                                    ),
                                });
                            }
                            first_sent = true;
                        }
                        let cur_tab = tab_ref.load(Ordering::SeqCst);
                        // 1s cadence on live telemetry tabs (0,1,2), 3s on static settings/RGB/automation tabs
                        let steps = if !first_sent || cur_tab <= 2 { 10 } else { 30 };
                        for _ in 0..steps {
                            if stop.load(Ordering::SeqCst) {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(if first_sent { 100 } else { 50 }));
                            if !first_sent && rev.load(Ordering::SeqCst) {
                                break;
                            }
                            let now_tab = tab_ref.load(Ordering::SeqCst);
                            if now_tab != prev_tab && now_tab <= 2 {
                                break;
                            }
                        }
                    }
                });
        }

        let spawn_game_scan = {
            let st_s = Arc::clone(&state);
            let pr_s = proxy.clone();
            move || {
                let st_bg = Arc::clone(&st_s);
                let pr_bg = pr_s.clone();
                let _ = std::thread::Builder::new()
                    .name("omenway-game-scan".into())
                    .spawn(move || {
                        let found = game_scanner::scan_installed_games();
                        let count = found.len();
                        let (rules_v, games_v) = if let Ok(mut guard) = st_bg.lock() {
                            guard.detected_games = found;
                            guard.games_scanned_once = true;
                            (
                                rules_json(&guard.config.automation.app_rules),
                                detected_games_json(
                                    &guard.detected_games,
                                    &guard.config.automation.app_rules,
                                ),
                            )
                        } else {
                            (json!([]), json!([]))
                        };
                        let toast = json!(format!("Detected {count} installed games."));
                        let _ = pr_bg.send_event(UiUserEvent::EvalJs {
                            session,
                            script: format!(
                                "if(window.__omenway){{window.__omenway.setRulesAndGames({rules_v},{games_v},false);window.__omenway.toast({toast});}}"
                            ),
                        });
                    });
            }
        };

        event_loop.run_return(|event, _, control_flow| {
            *control_flow = ControlFlow::Wait;
            match event {
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    ..
                } => {
                    *control_flow = ControlFlow::Exit;
                }
                Event::UserEvent(UiUserEvent::CloseWindow { session: s }) if s == session => {
                    *control_flow = ControlFlow::Exit;
                }
                Event::UserEvent(UiUserEvent::ShowWindow { session: s }) if s == session => {
                    if !revealed.swap(true, Ordering::SeqCst) {
                        let _ = webview.set_visible(true);
                        window.set_visible(true);
                        #[cfg(windows)]
                        win_focus::bring_hwnd_to_front(hwnd, true);
                    }
                }
                Event::UserEvent(UiUserEvent::SetDarkTitlebar { session: s, dark })
                    if s == session =>
                {
                    #[cfg(windows)]
                    win_focus::apply_fluent_dwm(hwnd, dark);
                }
                Event::UserEvent(UiUserEvent::EvalJs { session: s, script }) if s == session => {
                    let _ = webview.evaluate_script(&script);
                }
                Event::UserEvent(UiUserEvent::Ipc { session: s, body }) if s == session => {
                    let Ok(msg) = serde_json::from_str::<Value>(&body) else {
                        return;
                    };
                    let kind = msg.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    match kind {
                        "ready" => {
                            if !init_done.swap(true, Ordering::SeqCst) {
                                let init_val = build_main_init_json(&state);
                                let _ = webview.evaluate_script(&format!(
                                    "window.__omenway && window.__omenway.init({init_val});"
                                ));
                                let need_scan = state
                                    .lock()
                                    .map(|g| !g.games_scanned_once)
                                    .unwrap_or(false);
                                if need_scan {
                                    spawn_game_scan();
                                }
                            }
                            if !revealed.swap(true, Ordering::SeqCst) {
                                let _ = webview.set_visible(true);
                                window.set_visible(true);
                                #[cfg(windows)]
                                win_focus::bring_hwnd_to_front(hwnd, true);
                            }
                        }
                        "set_tab" => {
                            let tab = msg.get("tab").and_then(|v| v.as_u64()).unwrap_or(0) as u8;
                            active_tab.store(tab, Ordering::SeqCst);
                        }
                        "select_profile" => {
                            let idx = msg.get("idx").and_then(|v| v.as_i64()).unwrap_or(1) as i32;
                            if let Ok(mut guard) = state.lock() {
                                let p = idx_to_profile(idx);
                                let toast = guard.apply_profile(p).unwrap_or_else(|e| e);
                                tray.update_icon(
                                    guard.tray_state_cached(),
                                    &format!("Omenway — {}", p.as_str()),
                                );
                                let active_turbo = guard.effective_turbo(guard.config.active_profile);
                                let pcfg = guard.config.profiles.get(guard.config.active_profile);
                                let active_plan = if pcfg.windows_power_plan_guid.is_some() {
                                    power::list_power_schemes()
                                        .ok()
                                        .and_then(|list| list.into_iter().find(|s| s.active))
                                        .map(|s| s.name)
                                } else {
                                    None
                                };
                                let pload = json!({
                                    "active_profile": profile_to_idx(guard.config.active_profile),
                                    "turbo_mode": turbo_to_idx(active_turbo),
                                    "max_fan_active": guard.fan_engine.is_max_fan_latched(),
                                    "min_fan_active": guard.fan_engine.is_min_fan_active(),
                                    "curve_active": guard.fan_engine.is_curve_active(),
                                    "profile_curve_enabled": pcfg.custom_curve_enabled,
                                    "fan_curve": curve_points_json(&guard.config),
                                    "power_plan_name": active_plan,
                                });
                                let tj = json!(toast);
                                let _ = webview.evaluate_script(&format!(
                                    "if(window.__omenway){{window.__omenway.profileLoaded({pload});window.__omenway.toast({tj});}}"
                                ));
                            }
                        }
                        "set_fan_auto" => {
                            if let Ok(mut guard) = state.lock() {
                                let err_opt = guard.set_fan_auto().err();
                                tray.update_icon(
                                    guard.tray_state_cached(),
                                    &format!("Omenway — {}", guard.config.active_profile.as_str()),
                                );
                                let pcfg = guard.config.profiles.get(guard.config.active_profile);
                                let th = json!({
                                    "max_fan_active": guard.fan_engine.is_max_fan_latched(),
                                    "min_fan_active": guard.fan_engine.is_min_fan_active(),
                                    "curve_active": guard.fan_engine.is_curve_active(),
                                    "profile_curve_enabled": pcfg.custom_curve_enabled,
                                });
                                let toast_js = match err_opt {
                                    Some(e) => format!("window.__omenway.toast({});", json!(format!("Fan Auto error: {e}"))),
                                    None => String::new(),
                                };
                                let _ = webview.evaluate_script(&format!(
                                    "if(window.__omenway){{window.__omenway.syncThermal({th});{toast_js}}}"
                                ));
                            }
                        }
                        "toggle_curve_enabled" => {
                            let enabled = msg.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
                            if let Ok(mut guard) = state.lock() {
                                guard.game_detect.on_manual_override();
                                let active = guard.config.active_profile;
                                let prev_curve = guard.config.profiles.get(active).custom_curve_enabled;
                                let snap = guard.fan_engine.snapshot();
                                guard.config.profiles.get_mut(active).custom_curve_enabled = enabled;
                                let pcfg = guard.config.profiles.get(active).clone();
                                let s = &mut *guard;
                                let action = s.fan_engine.set_profile(active, &pcfg);
                                let res = s
                                    .fan_engine
                                    .apply_action(action, &s.wmi)
                                    .map_err(|e| e.to_string())
                                    .and_then(|()| {
                                        if s.fan_engine.is_auto_or_curve_active() {
                                            let _ = s.wmi.set_fan_mode(
                                                omenway::hw::fan_engine::profile_to_fan_mode(active),
                                            );
                                            std::thread::sleep(Duration::from_millis(50));
                                            s.apply_curve_now()
                                        } else {
                                            Ok(())
                                        }
                                    });
                                if let Err(ref e) = res {
                                    s.fan_engine.restore_snapshot(snap);
                                    s.config.profiles.get_mut(active).custom_curve_enabled = prev_curve;
                                    let _ = e;
                                } else {
                                    let _ = s.store.save(&s.config);
                                }
                                tray.update_icon(s.tray_state_cached(), "Omenway");
                                let pcfg_now = s.config.profiles.get(active);
                                let th = json!({
                                    "max_fan_active": s.fan_engine.is_max_fan_latched(),
                                    "min_fan_active": s.fan_engine.is_min_fan_active(),
                                    "curve_active": s.fan_engine.is_curve_active(),
                                    "profile_curve_enabled": pcfg_now.custom_curve_enabled,
                                });
                                let toast_js = match res {
                                    Err(e) => format!("window.__omenway.toast({});", json!(format!("Fan curve error: {e}"))),
                                    Ok(()) => String::new(),
                                };
                                let _ = webview.evaluate_script(&format!(
                                    "if(window.__omenway){{window.__omenway.syncThermal({th});{toast_js}}}"
                                ));
                            }
                        }
                        "apply_fan_curve" => {
                            if let Some(arr) = msg.get("points").and_then(|v| v.as_array()) {
                                let pts: Vec<FanCurvePoint> = arr
                                    .iter()
                                    .filter_map(|p| {
                                        let a = p.as_array()?;
                                        Some(FanCurvePoint {
                                            temp_c: a.first()?.as_u64()? as u8,
                                            speed_pct: a.get(1)?.as_u64()? as u8,
                                        })
                                    })
                                    .collect();
                                if pts.len() == 5 {
                                    if let Ok(mut guard) = state.lock() {
                                        guard.game_detect.on_manual_override();
                                        let active = guard.config.active_profile;
                                        let snap = guard.fan_engine.snapshot();
                                        let p = guard.config.profiles.get_mut(active);
                                        p.fan_curve = pts;
                                        p.normalize_curve();
                                        let enabled = p.custom_curve_enabled;
                                        let normalized = p.fan_curve.clone();
                                        let s = &mut *guard;
                                        let clear_act = s.fan_engine.set_curve(normalized, enabled);
                                        let res = s
                                            .fan_engine
                                            .apply_action(clear_act, &s.wmi)
                                            .map_err(|e| e.to_string())
                                            .and_then(|()| {
                                                if enabled {
                                                    s.apply_curve_now()
                                                } else {
                                                    Ok(())
                                                }
                                            });
                                        if res.is_err() {
                                            s.fan_engine.restore_snapshot(snap);
                                        }
                                        let _ = s.store.save(&s.config);
                                        let pcfg_now = s.config.profiles.get(active);
                                        let th = json!({
                                            "max_fan_active": s.fan_engine.is_max_fan_latched(),
                                            "min_fan_active": s.fan_engine.is_min_fan_active(),
                                            "curve_active": s.fan_engine.is_curve_active(),
                                            "profile_curve_enabled": pcfg_now.custom_curve_enabled,
                                        });
                                        let msg_str = match res {
                                            Ok(()) => "Fan curve applied safely.".to_string(),
                                            Err(e) => format!("Fan curve WMI error: {e}"),
                                        };
                                        let tj = json!(msg_str);
                                        let _ = webview.evaluate_script(&format!(
                                            "if(window.__omenway){{window.__omenway.syncThermal({th});window.__omenway.toast({tj});}}"
                                        ));
                                    }
                                }
                            }
                        }
                        "reset_fan_curve" => {
                            if let Ok(mut guard) = state.lock() {
                                let active = guard.config.active_profile;
                                let def = match active {
                                    ProfileId::Silent => ProfileConfig::silent_default(),
                                    ProfileId::Balanced => ProfileConfig::balanced_default(),
                                    ProfileId::Performance => ProfileConfig::performance_default(),
                                    ProfileId::Custom => ProfileConfig::custom_default(),
                                };
                                let enabled = guard.config.profiles.get(active).custom_curve_enabled;
                                guard.config.profiles.get_mut(active).fan_curve = def.fan_curve.clone();
                                let s = &mut *guard;
                                let clear_act = s.fan_engine.set_curve(def.fan_curve, enabled);
                                let _ = s.fan_engine.apply_action(clear_act, &s.wmi);
                                if enabled {
                                    let _ = s.apply_curve_now();
                                }
                                let _ = s.store.save(&s.config);
                                let active_turbo = s.effective_turbo(active);
                                let pcfg = s.config.profiles.get(active);
                                let pload = json!({
                                    "active_profile": profile_to_idx(active),
                                    "turbo_mode": turbo_to_idx(active_turbo),
                                    "max_fan_active": s.fan_engine.is_max_fan_latched(),
                                    "min_fan_active": s.fan_engine.is_min_fan_active(),
                                    "curve_active": s.fan_engine.is_curve_active(),
                                    "profile_curve_enabled": pcfg.custom_curve_enabled,
                                    "fan_curve": curve_points_json(&s.config),
                                });
                                let _ = webview.evaluate_script(&format!(
                                    "if(window.__omenway){{window.__omenway.profileLoaded({pload});window.__omenway.toast('Fan curve reset to defaults.');}}"
                                ));
                            }
                        }
                        "toggle_max_fan" => {
                            let enabled = msg.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
                            if let Ok(mut guard) = state.lock() {
                                let err_opt = guard.toggle_max_fan(enabled).err();
                                tray.update_icon(guard.tray_state_cached(), "Omenway");
                                let pcfg = guard.config.profiles.get(guard.config.active_profile);
                                let th = json!({
                                    "max_fan_active": guard.fan_engine.is_max_fan_latched(),
                                    "min_fan_active": guard.fan_engine.is_min_fan_active(),
                                    "curve_active": guard.fan_engine.is_curve_active(),
                                    "profile_curve_enabled": pcfg.custom_curve_enabled,
                                });
                                let toast_js = match err_opt {
                                    Some(e) => format!("window.__omenway.toast({});", json!(format!("Max Fan error: {e}"))),
                                    None => String::new(),
                                };
                                let _ = webview.evaluate_script(&format!(
                                    "if(window.__omenway){{window.__omenway.syncThermal({th});{toast_js}}}"
                                ));
                            }
                        }
                        "toggle_min_fan" => {
                            let enabled = msg.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
                            if let Ok(mut guard) = state.lock() {
                                let err_opt = guard.toggle_min_fan(enabled).err();
                                tray.update_icon(guard.tray_state_cached(), "Omenway");
                                let pcfg = guard.config.profiles.get(guard.config.active_profile);
                                let th = json!({
                                    "max_fan_active": guard.fan_engine.is_max_fan_latched(),
                                    "min_fan_active": guard.fan_engine.is_min_fan_active(),
                                    "curve_active": guard.fan_engine.is_curve_active(),
                                    "profile_curve_enabled": pcfg.custom_curve_enabled,
                                });
                                let toast_js = match err_opt {
                                    Some(e) => format!("window.__omenway.toast({});", json!(format!("Min Fan error: {e}"))),
                                    None => String::new(),
                                };
                                let _ = webview.evaluate_script(&format!(
                                    "if(window.__omenway){{window.__omenway.syncThermal({th});{toast_js}}}"
                                ));
                            }
                        }
                        "select_turbo" => {
                            let idx = msg.get("idx").and_then(|v| v.as_i64()).unwrap_or(1) as i32;
                            if let Ok(mut guard) = state.lock() {
                                let res = guard.apply_turbo(idx_to_turbo(idx)).unwrap_or_else(|e| e);
                                let tj = json!(res);
                                let _ = webview.evaluate_script(&format!(
                                    "window.__omenway && window.__omenway.toast({tj});"
                                ));
                            }
                        }
                        "cycle_power_plan" => {
                            let st_bg = Arc::clone(&state);
                            let pr_bg = proxy.clone();
                            let _ = std::thread::Builder::new()
                                .name("omenway-power-plan".into())
                                .spawn(move || {
                                    if let Ok(schemes) = power::list_power_schemes() {
                                        if !schemes.is_empty() {
                                            let cur = schemes.iter().position(|s| s.active).unwrap_or(0);
                                            let next = &schemes[(cur + 1) % schemes.len()];
                                            if power::set_active_power_scheme(&next.guid).is_ok() {
                                                if let Ok(mut guard) = st_bg.lock() {
                                                    let active = guard.config.active_profile;
                                                    guard
                                                        .config
                                                        .profiles
                                                        .get_mut(active)
                                                        .windows_power_plan_guid = Some(next.guid.clone());
                                                    let _ = guard.store.save(&guard.config);
                                                }
                                                let nj = json!(next.name);
                                                let tj = json!(format!("Power plan: {}", next.name));
                                                let _ = pr_bg.send_event(UiUserEvent::EvalJs {
                                                    session,
                                                    script: format!(
                                                        "if(window.__omenway){{window.__omenway.setPowerPlan({nj});window.__omenway.toast({tj});}}"
                                                    ),
                                                });
                                            }
                                        }
                                    }
                                });
                        }
                        "select_mux_mode" => {
                            let idx = msg.get("idx").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                            let st_bg = Arc::clone(&state);
                            let pr_bg = proxy.clone();
                            let _ = std::thread::Builder::new()
                                .name("omenway-mux".into())
                                .spawn(move || {
                                    if let Ok(mut guard) = st_bg.lock() {
                                        let mode = if idx == 1 { GpuMode::Discrete } else { GpuMode::Hybrid };
                                        match guard.wmi.set_gpu_mode(mode) {
                                            Ok(()) => {
                                                guard.config.last_mux_mode = Some(if idx == 1 { 1 } else { 0 });
                                                let _ = guard.store.save(&guard.config);
                                                let tj = json!(format!("MUX set to {mode:?} — restart required."));
                                                let _ = pr_bg.send_event(UiUserEvent::EvalJs {
                                                    session,
                                                    script: format!(
                                                        "if(window.__omenway){{window.__omenway.setMuxMode({idx});window.__omenway.toast({tj});}}"
                                                    ),
                                                });
                                            }
                                            Err(e) => {
                                                let cur = i32::from(guard.config.last_mux_mode.unwrap_or(0));
                                                let tj = json!(format!("MUX error: {e}"));
                                                let _ = pr_bg.send_event(UiUserEvent::EvalJs {
                                                    session,
                                                    script: format!(
                                                        "if(window.__omenway){{window.__omenway.setMuxMode({cur});window.__omenway.toast({tj});}}"
                                                    ),
                                                });
                                            }
                                        }
                                    }
                                });
                        }
                        "set_refresh_rate" => {
                            let hz = msg.get("hz").and_then(|v| v.as_u64()).unwrap_or(60) as u32;
                            match gpu_display::set_panel_refresh_rate(hz) {
                                Ok(info) => {
                                    if let Ok(mut guard) = state.lock() {
                                        guard.cached_hz_label = format!("{} Hz", info.current_hz);
                                    }
                                    let sum = json!(format!("{}x{} @ {} Hz", info.width, info.height, info.current_hz));
                                    let _ = webview.evaluate_script(&format!(
                                        "window.__omenway && window.__omenway.setHz({}, {sum});",
                                        info.current_hz
                                    ));
                                }
                                Err(e) => {
                                    let tj = json!(format!("Refresh rate error: {e}"));
                                    let _ = webview.evaluate_script(&format!(
                                        "window.__omenway && window.__omenway.toast({tj});"
                                    ));
                                }
                            }
                        }
                        "kill_dgpu_process" => {
                            let pid = msg.get("pid").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                            let pr_bg = proxy.clone();
                            let _ = std::thread::Builder::new()
                                .name("omenway-kill-proc".into())
                                .spawn(move || {
                                    let txt = match gpu_display::terminate_process_by_pid(pid) {
                                        Ok(ok_msg) => ok_msg,
                                        Err(err_msg) => err_msg,
                                    };
                                    let tj = json!(txt);
                                    let _ = pr_bg.send_event(UiUserEvent::EvalJs {
                                        session,
                                        script: format!(
                                            "window.__omenway && window.__omenway.toast({tj});"
                                        ),
                                    });
                                });
                        }
                        "apply_keyboard_rgb" => {
                            let enabled = msg.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
                            let zone = msg.get("zone").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                            let r = msg.get("r").and_then(|v| v.as_u64()).unwrap_or(255) as u8;
                            let g = msg.get("g").and_then(|v| v.as_u64()).unwrap_or(255) as u8;
                            let b = msg.get("b").and_then(|v| v.as_u64()).unwrap_or(255) as u8;
                            let br = msg.get("brightness").and_then(|v| v.as_u64()).unwrap_or(100).min(100) as u8;
                            let eff = msg.get("effect").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                            if let Ok(mut guard) = state.lock() {
                                let s = &mut *guard;
                                let effect = KeyboardEffect::from_ui_index(eff);
                                match s
                                    .keyboard_rgb
                                    .set_zone_color(&s.wmi, zone, [r, g, b], enabled, br, effect)
                                {
                                    Ok(()) => {
                                        s.kbd_light_on = enabled;
                                        s.config.keyboard.enabled = enabled;
                                        s.config.keyboard.brightness_pct = br;
                                        s.config.keyboard.effect = eff.clamp(0, 3);
                                        s.config.keyboard.zone_colors = s.keyboard_rgb.state().zone_colors;
                                        let _ = s.store.save(&s.config);
                                    }
                                    Err(e) => {
                                        let tj = json!(format!("Keyboard RGB error: {e}"));
                                        let _ = webview.evaluate_script(&format!(
                                            "window.__omenway && window.__omenway.toast({tj});"
                                        ));
                                    }
                                }
                            }
                        }
                        "save_automations" => {
                            let ac_dc = msg.get("ac_dc").and_then(|v| v.as_bool()).unwrap_or(true);
                            let dc_60hz = msg.get("dc_60hz").and_then(|v| v.as_bool()).unwrap_or(true);
                            let dc_kbd = msg.get("dc_kbd").and_then(|v| v.as_bool()).unwrap_or(true);
                            let game_det = msg.get("game_detect").and_then(|v| v.as_bool()).unwrap_or(true);
                            let omen_k = msg.get("omen_key").and_then(|v| v.as_bool()).unwrap_or(true);
                            let osd = msg.get("osd").and_then(|v| v.as_bool()).unwrap_or(true);
                            hotkeys::set_omen_key_enabled(omen_k);
                            if let Ok(mut guard) = state.lock() {
                                let a = &mut guard.config.automation;
                                a.ac_dc_auto_switch = ac_dc;
                                a.dc_switch_to_60hz = dc_60hz;
                                a.dc_dim_keyboard = dc_kbd;
                                a.auto_game_detect = game_det;
                                a.omen_key_enabled = omen_k;
                                a.osd_enabled = osd;
                                let _ = guard.store.save(&guard.config);
                            }
                        }
                        "add_app_rule" => {
                            let exe = msg.get("exe").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                            let prof_idx = msg.get("profile").and_then(|v| v.as_i64()).unwrap_or(2) as i32;
                            if !exe.is_empty() {
                                if let Ok(mut guard) = state.lock() {
                                    let profile = idx_to_profile(prof_idx);
                                    guard
                                        .config
                                        .automation
                                        .app_rules
                                        .retain(|r| !r.exe_name.eq_ignore_ascii_case(&exe));
                                    guard.config.automation.app_rules.push(AppProfileRule {
                                        exe_name: exe,
                                        profile,
                                        enabled: true,
                                    });
                                    let _ = guard.store.save(&guard.config);
                                    let rv = rules_json(&guard.config.automation.app_rules);
                                    let gv = detected_games_json(
                                        &guard.detected_games,
                                        &guard.config.automation.app_rules,
                                    );
                                    let _ = webview.evaluate_script(&format!(
                                        "if(window.__omenway){{window.__omenway.setRulesAndGames({rv},{gv},false);window.__omenway.toast('Application rule added.');}}"
                                    ));
                                }
                            }
                        }
                        "remove_app_rule" => {
                            let exe = msg.get("exe").and_then(|v| v.as_str()).unwrap_or("");
                            if let Ok(mut guard) = state.lock() {
                                guard
                                    .config
                                    .automation
                                    .app_rules
                                    .retain(|r| !r.exe_name.eq_ignore_ascii_case(exe));
                                let _ = guard.store.save(&guard.config);
                                let rv = rules_json(&guard.config.automation.app_rules);
                                let gv = detected_games_json(
                                    &guard.detected_games,
                                    &guard.config.automation.app_rules,
                                );
                                let _ = webview.evaluate_script(&format!(
                                    "if(window.__omenway){{window.__omenway.setRulesAndGames({rv},{gv},false);window.__omenway.toast('Application rule removed.');}}"
                                ));
                            }
                        }
                        "scan_installed_games" => {
                            if let Ok(guard) = state.lock() {
                                let rv = rules_json(&guard.config.automation.app_rules);
                                let gv = detected_games_json(
                                    &guard.detected_games,
                                    &guard.config.automation.app_rules,
                                );
                                let _ = webview.evaluate_script(&format!(
                                    "window.__omenway && window.__omenway.setRulesAndGames({rv},{gv},true);"
                                ));
                            }
                            spawn_game_scan();
                        }
                        "select_theme_mode" => {
                            let idx = msg.get("idx").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                            let mode = match idx {
                                1 => ThemeMode::Dark,
                                2 => ThemeMode::Light,
                                _ => ThemeMode::System,
                            };
                            if let Ok(mut guard) = state.lock() {
                                guard.config.ui.theme = mode;
                                let _ = guard.store.save(&guard.config);
                            }
                            let dark = resolve_is_dark(mode);
                            let _ = proxy.send_event(UiUserEvent::SetDarkTitlebar { session, dark });
                            let _ = webview.evaluate_script(&format!(
                                "window.__omenway && window.__omenway.setTheme({dark});"
                            ));
                        }
                        "select_language" => {
                            let idx = msg.get("idx").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                            let code = SUPPORTED_LANGUAGES
                                .get(idx)
                                .map(|&(c, _)| c)
                                .unwrap_or("en");
                            if let Ok(mut guard) = state.lock() {
                                guard.config.ui.language = Some(code.to_string());
                                let _ = guard.store.save(&guard.config);
                            }
                            let tr = Translations::load(code);
                            let tr_j = translations_json(&tr);
                            let _ = webview.evaluate_script(&format!(
                                "window.__omenway && window.__omenway.setI18n({tr_j});"
                            ));
                        }
                        "select_tray_temp" => {
                            let idx = msg.get("idx").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                            if let Ok(mut guard) = state.lock() {
                                guard.config.ui.tray_live_temp = match idx {
                                    1 => TrayTempSource::Cpu,
                                    2 => TrayTempSource::Gpu,
                                    _ => TrayTempSource::Off,
                                };
                                if guard.config.ui.tray_live_temp == TrayTempSource::Off {
                                    guard.last_tray_temp = None;
                                }
                                let _ = guard.store.save(&guard.config);
                                tray.update_icon(
                                    guard.tray_state_cached(),
                                    &format!("Omenway — {}", guard.config.active_profile.as_str()),
                                );
                            }
                        }
                        "toggle_startup_task" => {
                            let enabled = msg.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
                            match updater::set_startup_task(enabled) {
                                Ok(()) => {
                                    if let Ok(mut guard) = state.lock() {
                                        guard.config.start_with_windows = enabled;
                                        guard.startup_task_enabled = enabled;
                                        let _ = guard.store.save(&guard.config);
                                    }
                                    let txt = if enabled {
                                        "Task Scheduler elevated startup enabled."
                                    } else {
                                        "Task Scheduler startup removed."
                                    };
                                    let tj = json!(txt);
                                    let _ = webview.evaluate_script(&format!(
                                        "window.__omenway && window.__omenway.toast({tj});"
                                    ));
                                }
                                Err(e) => {
                                    let tj = json!(format!("Task Scheduler error: {e}"));
                                    let revert = !enabled;
                                    let _ = webview.evaluate_script(&format!(
                                        "if(window.__omenway){{window.__omenway.setStartup({revert});window.__omenway.toast({tj});}}"
                                    ));
                                }
                            }
                        }
                        "stop_hp_services" => {
                            let fn_bg = Arc::clone(&hp_stop_fn);
                            let pr_bg = proxy.clone();
                            let _ = std::thread::Builder::new()
                                .name("omenway-hp-stop".into())
                                .spawn(move || {
                                    let txt = fn_bg();
                                    let j = json!(txt);
                                    let _ = pr_bg.send_event(UiUserEvent::EvalJs {
                                        session,
                                        script: format!(
                                            "if(window.__omenway){{window.__omenway.setHpStatus({j});window.__omenway.toast({j});}}"
                                        ),
                                    });
                                });
                        }
                        "restore_hp_services" => {
                            let fn_bg = Arc::clone(&hp_restore_fn);
                            let pr_bg = proxy.clone();
                            let _ = std::thread::Builder::new()
                                .name("omenway-hp-restore".into())
                                .spawn(move || {
                                    let txt = fn_bg();
                                    let j = json!(txt);
                                    let _ = pr_bg.send_event(UiUserEvent::EvalJs {
                                        session,
                                        script: format!(
                                            "if(window.__omenway){{window.__omenway.setHpStatus({j});window.__omenway.toast({j});}}"
                                        ),
                                    });
                                });
                        }
                        "check_updates" => {
                            let _ = webview.evaluate_script(
                                "window.__omenway && window.__omenway.toast('Checking GitHub Releases...');",
                            );
                            let st_bg = Arc::clone(&state);
                            let tr_bg = tray.clone();
                            let pr_bg = proxy.clone();
                            let _ = std::thread::Builder::new()
                                .name("omenway-update-check".into())
                                .spawn(move || match updater::check_latest_release() {
                                    Ok(Some(info)) => {
                                        let tag = info.tag_name.clone();
                                        if let Ok(mut guard) = st_bg.lock() {
                                            guard.update_available = true;
                                            guard.update_version = tag.clone();
                                            guard.pending_update = Some(info);
                                            tr_bg.update_icon(
                                                guard.tray_state_cached(),
                                                &format!("Omenway — Update {tag} available!"),
                                            );
                                        }
                                        let tj = json!(tag);
                                        let msg = json!(format!("Update available: {tag}"));
                                        let _ = pr_bg.send_event(UiUserEvent::EvalJs {
                                            session,
                                            script: format!(
                                                "if(window.__omenway){{window.__omenway.setUpdate(true,{tj});window.__omenway.toast({msg});}}"
                                            ),
                                        });
                                    }
                                    Ok(None) => {
                                        let _ = pr_bg.send_event(UiUserEvent::EvalJs {
                                            session,
                                            script: "window.__omenway && window.__omenway.toast('You are running the latest version.');".into(),
                                        });
                                    }
                                    Err(e) => {
                                        let msg = json!(format!("Update check failed: {e}"));
                                        let _ = pr_bg.send_event(UiUserEvent::EvalJs {
                                            session,
                                            script: format!(
                                                "window.__omenway && window.__omenway.toast({msg});"
                                            ),
                                        });
                                    }
                                });
                        }
                        "install_update" => {
                            let (maybe_info, mode) = match state.lock() {
                                Ok(g) => (g.pending_update.clone(), g.store.mode),
                                Err(_) => return,
                            };
                            let Some(info) = maybe_info else {
                                let _ = webview.evaluate_script(
                                    "window.__omenway && window.__omenway.toast('Check for updates first.');",
                                );
                                return;
                            };
                            let dl_msg = json!(format!("Downloading {}...", info.tag_name));
                            let _ = webview.evaluate_script(&format!(
                                "window.__omenway && window.__omenway.toast({dl_msg});"
                            ));
                            let pr_bg = proxy.clone();
                            let quit_bg = Arc::clone(&request_quit);
                            let _ = std::thread::Builder::new()
                                .name("omenway-update-install".into())
                                .spawn(move || match updater::download_and_install_update(&info, mode) {
                                    Ok(true) => {
                                        let _ = pr_bg.send_event(UiUserEvent::CloseWindow { session });
                                        quit_bg();
                                    }
                                    Ok(false) => {}
                                    Err(e) => {
                                        let msg = json!(format!("Update install failed: {e}"));
                                        let _ = pr_bg.send_event(UiUserEvent::EvalJs {
                                            session,
                                            script: format!(
                                                "window.__omenway && window.__omenway.toast({msg});"
                                            ),
                                        });
                                    }
                                });
                        }
                        "save_diagnostic_dump" => {
                            let st_bg = Arc::clone(&state);
                            let db_bg = Arc::clone(&diag_builder);
                            let pr_bg = proxy.clone();
                            let _ = webview.evaluate_script(
                                "window.__omenway && window.__omenway.toast('Generating diagnostic report...');",
                            );
                            let _ = std::thread::Builder::new()
                                .name("omenway-diag-dump".into())
                                .spawn(move || {
                                    if let Ok(store) = st_bg.lock().map(|g| g.store.clone()) {
                                        let report = db_bg(&store);
                                        let out_path = store.data_dir.join("omenway-diagnostic.txt");
                                        let _ = std::fs::create_dir_all(&store.data_dir);
                                        let txt = match std::fs::write(&out_path, report) {
                                            Ok(()) => format!("Saved: {}", out_path.display()),
                                            Err(e) => format!("Save failed: {e}"),
                                        };
                                        let tj = json!(txt);
                                        let _ = pr_bg.send_event(UiUserEvent::EvalJs {
                                            session,
                                            script: format!(
                                                "window.__omenway && window.__omenway.toast({tj});"
                                            ),
                                        });
                                    }
                                });
                        }
                        "unlock_advanced" => {
                            if let Ok(mut guard) = state.lock() {
                                guard.config.advanced.disclaimer_accepted = true;
                                let _ = guard.store.save(&guard.config);
                            }
                        }
                        "save_advanced" => {
                            let fs = msg.get("fs").and_then(|v| v.as_u64()).unwrap_or(95) as u8;
                            let hu = msg.get("hu").and_then(|v| v.as_u64()).unwrap_or(5) as u8;
                            let hd = msg.get("hd").and_then(|v| v.as_u64()).unwrap_or(7) as u8;
                            let delay = msg.get("delay").and_then(|v| v.as_u64()).unwrap_or(3) as u8;
                            let wd = msg.get("wd").and_then(|v| v.as_u64()).unwrap_or(45) as u16;
                            let max_lvl = msg.get("max").and_then(|v| v.as_u64()).unwrap_or(55) as u8;
                            if let Ok(mut guard) = state.lock() {
                                let adv_clone = {
                                    let adv = &mut guard.config.advanced;
                                    adv.failsafe_temp_c = fs;
                                    adv.hysteresis_up_c = hu;
                                    adv.hysteresis_down_c = hd;
                                    adv.response_delay_secs = delay;
                                    adv.watchdog_interval_secs = wd;
                                    adv.max_fan_level_override = Some(max_lvl);
                                    adv.clone()
                                };
                                let board_max = guard.wmi.capabilities().max_fan_level;
                                guard.fan_engine.update_advanced(adv_clone, board_max);
                                let new_max_rpm = i32::from(guard.fan_engine.status().max_fan_level) * 100;
                                if guard.fan_engine.is_curve_active() {
                                    let _ = guard.apply_curve_now();
                                } else if guard.fan_engine.is_min_fan_active() {
                                    let _ = guard.apply_min_fan_internal(true);
                                }
                                let _ = guard.store.save(&guard.config);
                                let _ = webview.evaluate_script(&format!(
                                    "if(window.__omenway){{window.__omenway.setMaxRpm({new_max_rpm});window.__omenway.toast('Advanced hardware settings saved.');}}"
                                ));
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        });

        stop_bg.store(true, Ordering::SeqCst);
        ACTIVE_UI_SESSION.store(0, Ordering::SeqCst);
        if let Ok(mut slot) = ACTIVE_UI_PROXY.lock() {
            *slot = None;
        }
        window.set_visible(false);
        drop(webview);
        drop(window);
        #[cfg(windows)]
        win_focus::trim_own_working_set();
        Ok(())
    });

    MAIN_WINDOW_HWND.store(0, Ordering::SeqCst);
    MAIN_WINDOW_OPEN.store(false, Ordering::SeqCst);
    result
}
