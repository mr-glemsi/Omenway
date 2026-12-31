#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ui_host;

use omenway::automation::game_detect::{self, ForegroundAppEvent, GameDetectDecision};
use omenway::automation::hotkeys::{self, HotkeyAction};
use omenway::automation::hp_services::HpServiceGuard;
use omenway::automation::power_events::PowerTransitionAction;
use omenway::config::{ConfigStore, ProfileId, TrayTempSource, TurboBoostMode};
use omenway::hw::gpu_display::{self, IdleSafeGpuMonitor};
use omenway::hw::keyboard_rgb;
use omenway::hw::power;
use omenway::hw::wmi_bios::HpWmiBios;
use omenway::tray::{self, TrayEvent};
use omenway::updater;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ui_host::SharedAppState;

const SINGLE_INSTANCE_MUTEX: &str = r"Global\Omenway_SingleInstance_v1";
const NAMED_PIPE_PATH: &str = r"\\.\pipe\Omenway_IPC_v1";

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

enum AppEvent {
    Tray(TrayEvent),
    Hotkey(HotkeyAction),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CliAction {
    RunDaemon,
    Diagnostic { out_path: Option<String> },
    SetProfile(ProfileId),
    SetTurbo(TurboBoostMode),
    RestoreAutoFan,
    Status,
    Quit,
    ShowHelp,
    ShowVersion,
}

fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Result<CliAction, String> {
    let mut iter = args.into_iter().skip(1);
    let Some(first) = iter.next() else {
        return Ok(CliAction::RunDaemon);
    };

    match first.as_str() {
        "-h" | "--help" => Ok(CliAction::ShowHelp),
        "-V" | "--version" => Ok(CliAction::ShowVersion),
        "--diag" | "--diagnostic" => {
            let mut out_path = None;
            while let Some(arg) = iter.next() {
                if arg == "--out" || arg == "-o" {
                    out_path = Some(
                        iter.next()
                            .ok_or_else(|| "--out requires a file path".to_string())?,
                    );
                } else {
                    return Err(format!("Unknown --diag argument: {arg}"));
                }
            }
            Ok(CliAction::Diagnostic { out_path })
        }
        "--profile" => {
            let val = iter
                .next()
                .ok_or_else(|| "--profile requires silent|balanced|performance|custom".to_string())?;
            let id = ProfileId::parse_cli(&val)
                .ok_or_else(|| format!("Invalid profile '{val}' (use silent|balanced|performance|custom)"))?;
            Ok(CliAction::SetProfile(id))
        }
        "--turbo" => {
            let val = iter
                .next()
                .ok_or_else(|| "--turbo requires off|efficient|aggressive".to_string())?;
            let mode = match val.trim().to_ascii_lowercase().as_str() {
                "off" | "disabled" | "kapali" | "0" => TurboBoostMode::Disabled,
                "efficient" | "verimli" | "3" => TurboBoostMode::Efficient,
                "aggressive" | "agresif" | "2" => TurboBoostMode::Aggressive,
                _ => return Err(format!("Invalid turbo mode '{val}' (use off|efficient|aggressive)")),
            };
            Ok(CliAction::SetTurbo(mode))
        }
        "--auto-fan" => Ok(CliAction::RestoreAutoFan),
        "--status" => Ok(CliAction::Status),
        "--quit" => Ok(CliAction::Quit),
        other => Err(format!("Unknown argument: {other}")),
    }
}

fn print_help() {
    println!(
        "Omenway v{} - Lightweight, driverless HP Omen / Victus control utility\n\
         \n\
         USAGE:\n\
           omenway.exe                         Start tray host (or focus running instance)\n\
           omenway.exe --diag [--out <file>]   Run read-only privacy-safe hardware diagnostic dump\n\
           omenway.exe --profile <mode>        Switch profile (silent|balanced|performance|custom)\n\
           omenway.exe --turbo <mode>          Set CPU Turbo Boost (off|efficient|aggressive)\n\
           omenway.exe --auto-fan              Hand fan control safely back to BIOS Auto\n\
           omenway.exe --status                Query live hardware & power status\n\
           omenway.exe --quit                  Gracefully stop running instance (restores Auto Fan)\n\
           omenway.exe --version               Print version\n\
         \n\
         DISCLAIMER: Unofficial open-source utility provided AS-IS without warranty.",
        env!("CARGO_PKG_VERSION")
    );
}

fn install_panic_auto_fan_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        eprintln!("[Omenway] Unexpected panic detected — restoring BIOS Auto Fan...");
        omenway::hw::wmi_bios::emergency_restore_auto_fan();
        default_hook(panic_info);
    }));
}

/// Ensures BIOS Auto Fan is always restored on normal application exit.
struct AutoFanDropGuard {
    state: Arc<Mutex<SharedAppState>>,
}

impl Drop for AutoFanDropGuard {
    fn drop(&mut self) {
        if let Ok(st) = self.state.lock() {
            if st.wmi.is_available() {
                let _ = st.wmi.restore_auto_fan(st.fan_engine.is_max_fan_latched());
            }
        }
    }
}

fn build_full_diagnostic_report(store: &ConfigStore) -> String {
    let wmi = HpWmiBios::open_and_probe();
    let mut report = wmi.build_diagnostic_report();

    let _ = writeln!(report);
    let _ = writeln!(report, "--- Storage & Power ---");
    let _ = writeln!(report, "Storage Mode       : {:?}", store.mode);
    match power::get_active_power_scheme() {
        Ok(g) => {
            let _ = writeln!(report, "Active Power Plan  : {g}");
        }
        Err(e) => {
            let _ = writeln!(report, "Active Power Plan  : Error ({e})");
        }
    }
    if let Ok(schemes) = power::list_power_schemes() {
        for sc in schemes {
            let marker = if sc.active { "*" } else { " " };
            let _ = writeln!(report, "  [{marker}] {} ({})", sc.name, sc.guid);
        }
    }
    match power::get_turbo_boost_mode() {
        Ok((ac, dc)) => {
            let _ = writeln!(report, "CPU Turbo Boost    : AC={ac:?}, DC={dc:?}");
        }
        Err(e) => {
            let _ = writeln!(report, "CPU Turbo Boost    : Error ({e})");
        }
    }
    match power::read_battery_telemetry() {
        Ok(b) => {
            let _ = writeln!(
                report,
                "Battery            : source={:?}, pct={:?}%, charging={}, discharging={}, rate={:?}W",
                b.power_source, b.charge_percent, b.charging, b.discharging, b.rate_watts
            );
            let _ = writeln!(
                report,
                "Battery Capacity   : design={:?} mWh, full={:?} mWh, rem={:?} mWh, wear={:?}%, cycles={:?}, mv={:?}",
                b.design_capacity_mwh,
                b.full_charged_capacity_mwh,
                b.remaining_capacity_mwh,
                b.wear_level_pct.map(|w| (w * 10.0).round() / 10.0),
                b.cycle_count,
                b.voltage_mv
            );
        }
        Err(e) => {
            let _ = writeln!(report, "Battery            : Error ({e})");
        }
    }

    let _ = writeln!(report);
    let _ = writeln!(report, "--- Idle-Safe GPU & Display ---");
    let gpu_mon = IdleSafeGpuMonitor::new();
    let dgpu_state = gpu_mon.probe_power_state();
    let _ = writeln!(report, "dGPU PnP State     : {dgpu_state:?} (probed without wake)");
    if !dgpu_state.is_asleep() {
        let g = gpu_mon.sample_if_awake(true);
        let _ = writeln!(
            report,
            "dGPU NVML          : avail={}, name={:?}, temp={:?}C, load={:?}%, wake_procs={}",
            g.nvml_available,
            g.name,
            g.temp_c,
            g.utilization_pct,
            g.waking_processes.len()
        );
    }
    match gpu_display::query_primary_panel() {
        Ok(d) => {
            let _ = writeln!(
                report,
                "Panel              : {} (internal={}), {}x{} @ {} Hz, supported={:?}",
                d.device_name, d.is_internal_panel, d.width, d.height, d.current_hz, d.supported_hz
            );
        }
        Err(e) => {
            let _ = writeln!(report, "Panel              : Error ({e})");
        }
    }

    let _ = writeln!(report);
    let _ = writeln!(report, "--- Keyboard HID & HP Services ---");
    let hid_list = keyboard_rgb::describe_hid_candidates();
    if hid_list.is_empty() {
        let _ = writeln!(report, "HID Candidates     : none (HP/Darfon)");
    } else {
        for item in hid_list {
            let _ = writeln!(report, "  HID: {item}");
        }
    }
    let svc_guard = HpServiceGuard::new(&store.data_dir);
    let _ = writeln!(report, "HP Services        : {}", svc_guard.summary_line());
    for svc in svc_guard.scan() {
        let _ = writeln!(
            report,
            "  {:<28} running={:<5} start={} backed_up={}",
            svc.name, svc.running, svc.start_type, svc.backed_up
        );
    }
    report
}

fn handle_ipc_command(
    cmd_line: &str,
    state: &Arc<Mutex<SharedAppState>>,
    events_tx: &mpsc::Sender<AppEvent>,
) -> String {
    let trimmed = cmd_line.trim();
    let mut parts = trimmed.split_whitespace();
    let Some(verb) = parts.next() else {
        return "ERR empty command".into();
    };

    match verb.to_ascii_uppercase().as_str() {
        "PING" => "OK PONG".into(),
        "SHOW" => {
            if ui_host::is_main_window_open() {
                ui_host::focus_main_window();
            } else if ui_host::is_mini_popup_open() {
                ui_host::request_upgrade_mini_to_main();
            } else {
                let _ = events_tx.send(AppEvent::Tray(TrayEvent::OpenMainWindow));
            }
            "OK SHOW".into()
        }
        "STATUS" => match state.lock() {
            Ok(st) => format!("OK {}", st.format_status()),
            Err(_) => "ERR lock poisoned".into(),
        },
        "PROFILE" => {
            let Some(arg) = parts.next() else {
                return "ERR missing profile".into();
            };
            let Some(id) = ProfileId::parse_cli(arg) else {
                return format!("ERR invalid profile {arg}");
            };
            let _ = events_tx.send(AppEvent::Tray(TrayEvent::SelectProfile(id)));
            format!("OK queued profile {}", id.as_str())
        }
        "TURBO" => {
            let Some(arg) = parts.next() else {
                return "ERR missing turbo mode".into();
            };
            let mode = match arg.to_ascii_lowercase().as_str() {
                "off" | "disabled" => TurboBoostMode::Disabled,
                "efficient" => TurboBoostMode::Efficient,
                "aggressive" => TurboBoostMode::Aggressive,
                _ => return format!("ERR invalid turbo mode {arg}"),
            };
            match state.lock() {
                Ok(mut st) => match st.apply_turbo(mode) {
                    Ok(msg) => format!("OK {msg}"),
                    Err(e) => format!("ERR {e}"),
                },
                Err(_) => "ERR lock poisoned".into(),
            }
        }
        "QUIT" => {
            SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
            let _ = events_tx.send(AppEvent::Tray(TrayEvent::QuitRequested));
            "OK SHUTTING_DOWN".into()
        }
        _ => format!("ERR unknown command {verb}"),
    }
}

fn next_profile_cycle(current: ProfileId) -> ProfileId {
    match current {
        ProfileId::Silent => ProfileId::Balanced,
        ProfileId::Balanced => ProfileId::Performance,
        ProfileId::Performance => ProfileId::Custom,
        ProfileId::Custom => ProfileId::Silent,
    }
}

#[cfg(windows)]
fn attach_parent_console_for_cli() {
    use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn main() {
    install_panic_auto_fan_hook();
    updater::cleanup_old_portable_binary();

    let raw_args: Vec<String> = std::env::args().collect();
    #[cfg(windows)]
    if raw_args.len() > 1 {
        attach_parent_console_for_cli();
    }

    let action = match parse_args(raw_args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("Error: {e}\nRun `omenway.exe --help` for usage.");
            std::process::exit(2);
        }
    };

    let store = ConfigStore::detect();

    match action {
        CliAction::ShowHelp => {
            print_help();
            return;
        }
        CliAction::ShowVersion => {
            println!("omenway {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        CliAction::Diagnostic { out_path } => {
            let report = build_full_diagnostic_report(&store);
            if let Some(path) = out_path {
                if let Err(e) = std::fs::write(&path, &report) {
                    eprintln!("Failed to write diagnostic report to {path}: {e}");
                    std::process::exit(1);
                }
                println!("Diagnostic report saved to {path}");
            } else {
                print!("{report}");
            }
            return;
        }
        CliAction::RestoreAutoFan => {
            let wmi = HpWmiBios::open_and_probe();
            if !wmi.is_available() {
                eprintln!("HP WMI BIOS unavailable; cannot restore Auto Fan.");
                std::process::exit(1);
            }
            let was_max = wmi.get_fan_max().unwrap_or(false);
            match wmi.restore_auto_fan(was_max) {
                Ok(()) => println!("BIOS Auto Fan control restored."),
                Err(e) => {
                    eprintln!("Failed to restore Auto Fan: {e}");
                    std::process::exit(1);
                }
            }
            return;
        }
        CliAction::SetProfile(profile) => {
            let msg = format!("PROFILE {}", profile.as_str());
            if let Ok(reply) = ipc::send_pipe_command(&msg) {
                println!("{reply}");
                return;
            }
            let cfg = store.load();
            let wmi = HpWmiBios::open_and_probe();
            let mut st = SharedAppState::new(store, cfg, wmi);
            match st.apply_profile(profile) {
                Ok(out) => println!("{out}"),
                Err(e) => {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
            }
            return;
        }
        CliAction::SetTurbo(mode) => {
            let arg = match mode {
                TurboBoostMode::Disabled => "off",
                TurboBoostMode::Efficient => "efficient",
                TurboBoostMode::Aggressive => "aggressive",
            };
            if let Ok(reply) = ipc::send_pipe_command(&format!("TURBO {arg}")) {
                println!("{reply}");
                return;
            }
            match power::set_turbo_boost_mode(mode) {
                Ok(()) => println!("Turbo={mode:?}"),
                Err(e) => {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
            }
            return;
        }
        CliAction::Status => {
            if let Ok(reply) = ipc::send_pipe_command("STATUS") {
                println!("{reply}");
                return;
            }
            let cfg = store.load();
            let wmi = HpWmiBios::open_and_probe();
            let st = SharedAppState::new(store, cfg, wmi);
            println!("{}", st.format_status());
            return;
        }
        CliAction::Quit => {
            match ipc::send_pipe_command("QUIT") {
                Ok(reply) => println!("{reply}"),
                Err(_) => println!("No running Omenway instance found."),
            }
            return;
        }
        CliAction::RunDaemon => {}
    }

    // Acquire single-instance lock; if already running, notify existing instance and exit.
    let _instance_lock = match ipc::acquire_single_instance(SINGLE_INSTANCE_MUTEX) {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            let _ = ipc::send_pipe_command("SHOW");
            return;
        }
        Err(e) => {
            eprintln!("Warning: could not create single-instance mutex ({e}); continuing.");
            ipc::MutexGuard::empty()
        }
    };

    ipc::install_ctrl_handler();

    let cfg = store.load();
    let wmi = HpWmiBios::open_and_probe();
    let state = Arc::new(Mutex::new(SharedAppState::new(store, cfg, wmi)));
    let _auto_fan_guard = AutoFanDropGuard {
        state: Arc::clone(&state),
    };

    // Apply persisted profile + keyboard lighting state on startup so hardware matches saved config
    if let Ok(mut guard) = state.lock() {
        let active = guard.config.active_profile;
        let _ = guard.apply_profile_auto(active);
        if guard.keyboard_rgb.is_supported() {
            let _ = guard.keyboard_rgb.apply_current(&guard.wmi);
        }
    }

    let (app_tx, app_rx) = mpsc::channel::<AppEvent>();

    // 1. Win32 Tray + Power/Shutdown event window thread
    let (tray_tx, tray_rx) = mpsc::channel::<TrayEvent>();
    let initial_tray = state
        .lock()
        .map(|s| s.tray_state_cached())
        .unwrap_or_default();
    let tray_ctrl = match tray::spawn_tray_thread(initial_tray, tray_tx) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Failed to initialize system tray: {e}");
            std::process::exit(1);
        }
    };

    // 1b. Dedicated STA UI thread so MainWindow / MiniPopup NEVER block tray, hotkeys, power, or quit
    let ui_ctrl = {
        let st_stop = Arc::clone(&state);
        let st_restore = Arc::clone(&state);
        let quit_tx = app_tx.clone();
        match ui_host::spawn_ui_thread(
            Arc::clone(&state),
            tray_ctrl.clone(),
            build_full_diagnostic_report,
            move || {
                if let Ok(mut guard) = st_stop.lock() {
                    let res = guard.hp_guard.stop_and_disable_all();
                    guard.hp_services_summary = guard.hp_guard.summary_line();
                    res.describe("Stopped & disabled")
                } else {
                    "State lock error".into()
                }
            },
            move || {
                if let Ok(mut guard) = st_restore.lock() {
                    let res = guard.hp_guard.restore_original_state();
                    guard.hp_services_summary = guard.hp_guard.summary_line();
                    res.describe("Restored")
                } else {
                    "State lock error".into()
                }
            },
            move || {
                SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
                let _ = quit_tx.send(AppEvent::Tray(TrayEvent::QuitRequested));
            },
        ) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("Failed to initialize UI thread: {e}");
                std::process::exit(1);
            }
        }
    };

    // Pre-warm hidden tray popup WebView2 once after startup so the very first click opens smoothly in <16ms
    {
        let ui_warm = ui_ctrl.clone();
        let _ = std::thread::Builder::new()
            .name("omenway-ui-warmup".into())
            .spawn(move || {
                std::thread::sleep(Duration::from_millis(900));
                if !SHUTDOWN_REQUESTED.load(Ordering::SeqCst) {
                    ui_warm.warmup_popup();
                }
            });
    }

    {
        let tx = app_tx.clone();
        let _ = std::thread::Builder::new()
            .name("omenway-tray-fwd".into())
            .spawn(move || {
                while let Ok(ev) = tray_rx.recv() {
                    if tx.send(AppEvent::Tray(ev)).is_err() {
                        break;
                    }
                }
            });
    }

    // 2. Global Hotkeys + OMEN Key dual-path (WH_KEYBOARD_LL + hpqBEvnt WMI)
    {
        let (hk_tx, hk_rx) = mpsc::channel::<HotkeyAction>();
        if hotkeys::spawn_hotkey_and_omen_listeners(hk_tx).is_ok() {
            let tx = app_tx.clone();
            let _ = std::thread::Builder::new()
                .name("omenway-hk-fwd".into())
                .spawn(move || {
                    while let Ok(ev) = hk_rx.recv() {
                        if tx.send(AppEvent::Hotkey(ev)).is_err() {
                            break;
                        }
                    }
                });
        }
    }

    // 3. Event-driven Fullscreen Game & Manual `.exe` Watcher (SetWinEventHook)
    // Evaluates immediately on its own thread so auto-switching works even while MainWindow is open!
    {
        let (fg_tx, fg_rx) = mpsc::channel::<ForegroundAppEvent>();
        if game_detect::spawn_foreground_watcher(fg_tx).is_ok() {
            let fg_state = Arc::clone(&state);
            let fg_tray = tray_ctrl.clone();
            let _ = std::thread::Builder::new()
                .name("omenway-fg-fwd".into())
                .spawn(move || {
                    while let Ok(fg) = fg_rx.recv() {
                        if SHUTDOWN_REQUESTED.load(Ordering::SeqCst) {
                            break;
                        }
                        if let Ok(mut guard) = fg_state.lock() {
                            let s = &mut *guard;
                            // Respect explicit manual MaxFan / MinFan overrides so game-detect never drops them back to Auto
                            if s.fan_engine.is_manual_override_active() {
                                continue;
                            }
                            let dec = s.game_detect.evaluate(
                                &fg,
                                &s.config.automation,
                                s.config.active_profile,
                            );
                            match dec {
                                GameDetectDecision::SwitchProfile { profile, reason }
                                    if s.config.active_profile != profile =>
                                {
                                    let _ = s.apply_profile_auto(profile);
                                    s.show_osd_if_enabled(
                                        "AUTO PROFILE",
                                        &format!("{} ({reason})", profile.as_str()),
                                    );
                                    fg_tray.update_icon(
                                        s.tray_state_cached(),
                                        &format!("Omenway — {}", profile.as_str()),
                                    );
                                }
                                GameDetectDecision::RestoreProfile(prev)
                                    if s.config.active_profile != prev =>
                                {
                                    let _ = s.apply_profile_auto(prev);
                                    s.show_osd_if_enabled(
                                        "OMENWAY",
                                        &format!("Restored: {}", prev.as_str()),
                                    );
                                    fg_tray.update_icon(
                                        s.tray_state_cached(),
                                        &format!("Omenway — {}", prev.as_str()),
                                    );
                                }
                                _ => {}
                            }
                        }
                    }
                });
        }
    }

    // 4. Named Pipe CLI bridge
    {
        let pipe_state = Arc::clone(&state);
        let pipe_tx = app_tx.clone();
        let _ = std::thread::Builder::new()
            .name("omenway-pipe".into())
            .spawn(move || ipc::run_pipe_server(pipe_state, pipe_tx));
    }

    // 5. Idle-safe Fan Watchdog, Always-On 95°C Failsafe, Closed-Loop EC Unstick & Live Tray Temp (2s cadence)
    {
        let wd_state = Arc::clone(&state);
        let wd_tray = tray_ctrl.clone();
        let _ = std::thread::Builder::new()
            .name("omenway-watchdog".into())
            .spawn(move || {
                let mut stuck_high_ticks: u8 = 0;
                let mut stuck_zero_ticks: u8 = 0;
                while !SHUTDOWN_REQUESTED.load(Ordering::SeqCst) {
                    for _ in 0..4 {
                        if SHUTDOWN_REQUESTED.load(Ordering::SeqCst) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(500));
                    }
                    // Sample dGPU & running game processes outside SharedAppState mutex (zero lock contention).
                    let (gpu_mon, need_proc_poll) = {
                        let Ok(guard) = wd_state.lock() else {
                            continue;
                        };
                        let poll = guard
                            .game_detect
                            .needs_process_poll(&guard.config.automation);
                        (Arc::clone(&guard.gpu_monitor), poll)
                    };
                    let running_exes = if need_proc_poll {
                        Some(game_detect::list_running_process_exes())
                    } else {
                        None
                    };
                    let gpu_t = if !gpu_mon.probe_power_state().is_asleep() {
                        gpu_mon.sample_if_awake(false).temp_c
                    } else {
                        None
                    };

                    let Ok(mut guard) = wd_state.lock() else {
                        continue;
                    };

                    // Reconcile tracked game/rule processes (keeps profile while Alt-Tabbed,
                    // restores only when the `.exe` actually exits, and detects background `.exe` rules).
                    if let Some(ref exes) = running_exes {
                        let s = &mut *guard;
                        if !s.fan_engine.is_manual_override_active() {
                            let dec = s.game_detect.evaluate_running_processes(
                                exes,
                                &s.config.automation,
                                s.config.active_profile,
                            );
                            match dec {
                                GameDetectDecision::SwitchProfile { profile, reason }
                                    if s.config.active_profile != profile =>
                                {
                                    let _ = s.apply_profile_auto(profile);
                                    s.show_osd_if_enabled(
                                        "AUTO PROFILE",
                                        &format!("{} ({reason})", profile.as_str()),
                                    );
                                }
                                GameDetectDecision::RestoreProfile(prev)
                                    if s.config.active_profile != prev =>
                                {
                                    let _ = s.apply_profile_auto(prev);
                                    s.show_osd_if_enabled(
                                        "OMENWAY",
                                        &format!("Restored: {}", prev.as_str()),
                                    );
                                }
                                _ => {}
                            }
                        }
                    }

                    if !guard.wmi.is_available() {
                        continue;
                    }
                    let tray_temp_src = guard.config.ui.tray_live_temp;

                    // Always sample CPU temp so the 95°C Thermal Failsafe protects hardware in ALL modes.
                    let cpu_t = guard.wmi.get_cpu_temp();

                    let st_mut = &mut *guard;
                    let action = st_mut.fan_engine.evaluate_tick(Instant::now(), cpu_t, gpu_t);
                    let _ = st_mut.fan_engine.apply_action(action, &st_mut.wmi);

                    // Closed-loop EC latch/stall guard:
                    // If EC latched itself at 5000-5500 RPM (e.g. Victus-S 8BD4 thermal latch) while
                    // target is much lower and temps already dropped, automatically break the latch.
                    let fan_st = st_mut.fan_engine.status();
                    if !fan_st.failsafe_active
                        && (st_mut.fan_engine.is_auto_or_curve_active()
                            || st_mut.fan_engine.is_min_fan_active())
                        && fan_st.target_wmi_level > 0
                    {
                        if let Ok((f1, f2)) = st_mut.wmi.get_fan_levels() {
                            let hw_max_lvl = f1.max(f2);
                            let target_lvl = fan_st.target_wmi_level;
                            if hw_max_lvl >= 36 && hw_max_lvl >= target_lvl.saturating_add(14) {
                                stuck_high_ticks = stuck_high_ticks.saturating_add(1);
                                if stuck_high_ticks >= 2 {
                                    stuck_high_ticks = 0;
                                    let target_mode = omenway::hw::fan_engine::profile_to_fan_mode(
                                        st_mut.config.active_profile,
                                    );
                                    let _ = st_mut
                                        .wmi
                                        .unstick_high_rpm_latch(target_mode, Some(target_lvl));
                                }
                            } else {
                                stuck_high_ticks = 0;
                            }

                            if f1 == 0 && f2 == 0 && cpu_t.unwrap_or(0) >= 50 {
                                stuck_zero_ticks = stuck_zero_ticks.saturating_add(1);
                                if stuck_zero_ticks >= 2 {
                                    stuck_zero_ticks = 0;
                                    let _ = st_mut.wmi.set_fan_level(target_lvl, target_lvl);
                                }
                            } else {
                                stuck_zero_ticks = 0;
                            }
                        }
                    } else {
                        stuck_high_ticks = 0;
                        stuck_zero_ticks = 0;
                    }

                    let tray_temp = match tray_temp_src {
                        TrayTempSource::Off => None,
                        TrayTempSource::Cpu => cpu_t,
                        TrayTempSource::Gpu => gpu_t,
                    };
                    st_mut.last_tray_temp = tray_temp;
                    let t_state = st_mut.tray_state_cached();
                    let tip = format!("Omenway — {}", st_mut.config.active_profile.as_str());
                    wd_tray.update_icon(t_state, &tip);
                }
            });
    }

    // 6. One-shot GitHub Releases startup check (5s delay, single request per launch)
    {
        let should_check = state
            .lock()
            .map(|s| s.config.check_updates_on_startup)
            .unwrap_or(true);
        if should_check {
            let upd_state = Arc::clone(&state);
            let upd_tray = tray_ctrl.clone();
            let _ = std::thread::Builder::new()
                .name("omenway-startup-update".into())
                .spawn(move || {
                    std::thread::sleep(Duration::from_secs(5));
                    if SHUTDOWN_REQUESTED.load(Ordering::SeqCst) {
                        return;
                    }
                    if let Ok(Some(info)) = updater::check_latest_release() {
                        let tag = info.tag_name.clone();
                        if let Ok(mut guard) = upd_state.lock() {
                            guard.update_available = true;
                            guard.update_version = tag.clone();
                            guard.pending_update = Some(info);
                            upd_tray.update_icon(
                                guard.tray_state_cached(),
                                &format!("Omenway — Update {tag} available!"),
                            );
                        }
                    }
                });
        }
    }

    // Main Event-Driven Loop (0.0% idle CPU; never blocked by UI windows)
    while let Ok(event) = app_rx.recv() {
        match event {
            AppEvent::Tray(TrayEvent::ToggleMiniPopup) => {
                ui_ctrl.toggle_mini_popup();
            }
            AppEvent::Tray(TrayEvent::OpenMainWindow)
            | AppEvent::Hotkey(HotkeyAction::OmenKeyPressed) => {
                ui_ctrl.open_main_window();
            }
            AppEvent::Tray(TrayEvent::SelectProfile(profile)) => {
                if let Ok(mut guard) = state.lock() {
                    let _ = guard.apply_profile(profile);
                    guard.show_osd_if_enabled("OMENWAY", &format!("Profile: {}", profile.as_str().to_uppercase()));
                    tray_ctrl.update_icon(
                        guard.tray_state_cached(),
                        &format!("Omenway — {}", profile.as_str()),
                    );
                }
            }
            AppEvent::Hotkey(HotkeyAction::CycleProfile) => {
                if let Ok(mut guard) = state.lock() {
                    let next = next_profile_cycle(guard.config.active_profile);
                    let _ = guard.apply_profile(next);
                    guard.show_osd_if_enabled("OMENWAY", &format!("Profile: {}", next.as_str().to_uppercase()));
                    tray_ctrl.update_icon(
                        guard.tray_state_cached(),
                        &format!("Omenway — {}", next.as_str()),
                    );
                }
            }
            AppEvent::Tray(TrayEvent::ToggleMaxFan)
            | AppEvent::Hotkey(HotkeyAction::ToggleMaxFan) => {
                if let Ok(mut guard) = state.lock() {
                    let next = !guard.fan_engine.is_max_fan_latched();
                    let _ = guard.toggle_max_fan(next);
                    guard.show_osd_if_enabled(
                        "OMENWAY",
                        if next { "MAX FAN: ON" } else { "MAX FAN: OFF" },
                    );
                    tray_ctrl.update_icon(guard.tray_state_cached(), "Omenway");
                }
            }
            AppEvent::Hotkey(HotkeyAction::ToggleRefreshRate) => {
                if let Ok(info) = gpu_display::toggle_panel_refresh_rate() {
                    if let Ok(mut guard) = state.lock() {
                        guard.cached_hz_label = format!("{} Hz", info.current_hz);
                        guard.show_osd_if_enabled("DISPLAY", &format!("{} Hz", info.current_hz));
                    }
                }
            }
            AppEvent::Tray(TrayEvent::PowerAcDcChanged) => {
                let Ok(bat) = power::read_battery_telemetry() else {
                    continue;
                };
                let cur_hz = gpu_display::query_primary_panel().ok().map(|d| d.current_hz);
                if let Ok(mut guard) = state.lock() {
                    let s = &mut *guard;
                    let decision = s.power_events.on_power_source_change(
                        bat.power_source,
                        &s.config.automation,
                        s.config.active_profile,
                        cur_hz,
                        s.kbd_light_on,
                    );
                    match decision {
                        PowerTransitionAction::SwitchToBattery {
                            target_profile,
                            switch_60hz,
                            dim_keyboard,
                        } => {
                            let _ = s.apply_profile_auto(target_profile);
                            if switch_60hz {
                                if let Ok(p) = gpu_display::query_primary_panel() {
                                    if let Ok(applied) = gpu_display::set_panel_refresh_rate(p.low_preset_hz()) {
                                        s.cached_hz_label = format!("{} Hz", applied.current_hz);
                                    }
                                }
                            }
                            if dim_keyboard {
                                s.kbd_light_on = false;
                                let _ = s.keyboard_rgb.set_enabled(&s.wmi, false);
                            }
                            s.show_osd_if_enabled("BATTERY MODE", "Silent • 60 Hz");
                            tray_ctrl.update_icon(s.tray_state_cached(), "Omenway — Battery");
                        }
                        PowerTransitionAction::RestoreAc(snap) => {
                            let _ = s.apply_profile_auto(snap.profile);
                            if let Some(hz) = snap.refresh_rate_hz {
                                if let Ok(applied) = gpu_display::set_panel_refresh_rate(hz) {
                                    s.cached_hz_label = format!("{} Hz", applied.current_hz);
                                }
                            }
                            s.kbd_light_on = snap.keyboard_light_on;
                            let _ = s.keyboard_rgb.set_enabled(&s.wmi, snap.keyboard_light_on);
                            s.show_osd_if_enabled("AC POWER", &format!("Restored: {}", snap.profile.as_str()));
                            tray_ctrl.update_icon(s.tray_state_cached(), "Omenway — AC");
                        }
                        PowerTransitionAction::None => {}
                    }
                }
            }
            AppEvent::Tray(TrayEvent::PowerResumedFromSleep) => {
                // Allow HP BIOS/EC 1.5s to settle after S3/Modern Standby wake, then restore fan + RGB + power.
                let st = Arc::clone(&state);
                let tr = tray_ctrl.clone();
                let _ = std::thread::Builder::new()
                    .name("omenway-sleep-recover".into())
                    .spawn(move || {
                        std::thread::sleep(Duration::from_millis(1500));
                        if let Ok(mut guard) = st.lock() {
                            let s = &mut *guard;
                            let active = s.config.active_profile;
                            let prev_mode = s.fan_engine.status().mode;
                            let _ = s.apply_profile_auto(active);
                            if prev_mode == omenway::hw::fan_engine::FanControlMode::MaxFan {
                                let _ = s.apply_max_fan_internal(true);
                            } else if prev_mode == omenway::hw::fan_engine::FanControlMode::MinFan {
                                let _ = s.apply_min_fan_internal(true);
                            }
                            let _ = s.keyboard_rgb.apply_current(&s.wmi);
                            tr.update_icon(
                                s.tray_state_cached(),
                                &format!("Omenway — {}", active.as_str()),
                            );
                        }
                    });
            }
            AppEvent::Tray(TrayEvent::SystemShutdown | TrayEvent::QuitRequested) => {
                SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
                ui_ctrl.shutdown();
                break;
            }
        }
    }

    tray_ctrl.shutdown();
}

#[cfg(windows)]
mod ipc {
    use super::{handle_ipc_command, AppEvent, SharedAppState, NAMED_PIPE_PATH, SHUTDOWN_REQUESTED};
    use std::ffi::c_void;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::Sender;
    use std::sync::{Arc, Mutex};
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, BOOL, ERROR_ALREADY_EXISTS, ERROR_PIPE_CONNECTED, HANDLE,
        INVALID_HANDLE_VALUE,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL,
        FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING,
        PIPE_ACCESS_DUPLEX,
    };
    use windows::Win32::System::Console::SetConsoleCtrlHandler;
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW,
        PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows::Win32::System::Threading::CreateMutexW;

    pub struct MutexGuard(Option<HANDLE>);

    impl MutexGuard {
        pub fn empty() -> Self {
            Self(None)
        }
    }

    impl Drop for MutexGuard {
        fn drop(&mut self) {
            if let Some(h) = self.0 {
                if !h.is_invalid() {
                    unsafe {
                        let _ = CloseHandle(h);
                    }
                }
            }
        }
    }

    pub fn acquire_single_instance(name: &str) -> Result<Option<MutexGuard>, String> {
        let name_h = HSTRING::from(name);
        unsafe {
            let handle = CreateMutexW(None, false, PCWSTR(name_h.as_ptr()))
                .map_err(|e| format!("CreateMutexW: {e}"))?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return Ok(None);
            }
            Ok(Some(MutexGuard(Some(handle))))
        }
    }

    unsafe extern "system" fn ctrl_handler(_ctrl_type: u32) -> BOOL {
        SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
        let _ = send_pipe_command("QUIT");
        BOOL(1)
    }

    pub fn install_ctrl_handler() {
        unsafe {
            let _ = SetConsoleCtrlHandler(Some(ctrl_handler), true);
        }
    }

    pub fn send_pipe_command(command: &str) -> Result<String, String> {
        let pipe_h = HSTRING::from(NAMED_PIPE_PATH);
        unsafe {
            let _ = WaitNamedPipeW(PCWSTR(pipe_h.as_ptr()), 1500);
            let handle = CreateFileW(
                PCWSTR(pipe_h.as_ptr()),
                FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .map_err(|e| format!("Connect pipe failed: {e}"))?;

            if handle == INVALID_HANDLE_VALUE {
                return Err("Invalid pipe handle".into());
            }

            let payload = format!("{command}\n");
            let mut written = 0u32;
            let write_res = WriteFile(handle, Some(payload.as_bytes()), Some(&mut written), None);
            if let Err(e) = write_res {
                let _ = CloseHandle(handle);
                return Err(format!("WriteFile pipe failed: {e}"));
            }
            let _ = FlushFileBuffers(handle);

            let mut buf = [0u8; 512];
            let mut read = 0u32;
            let _ = ReadFile(handle, Some(&mut buf), Some(&mut read), None);
            let _ = CloseHandle(handle);

            Ok(String::from_utf8_lossy(&buf[..read as usize])
                .trim()
                .to_string())
        }
    }

    pub fn run_pipe_server(state: Arc<Mutex<SharedAppState>>, events_tx: Sender<AppEvent>) {
        let pipe_h = HSTRING::from(NAMED_PIPE_PATH);
        while !SHUTDOWN_REQUESTED.load(Ordering::SeqCst) {
            let handle = unsafe {
                CreateNamedPipeW(
                    PCWSTR(pipe_h.as_ptr()),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    PIPE_UNLIMITED_INSTANCES,
                    1024,
                    1024,
                    0,
                    None,
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                std::thread::sleep(std::time::Duration::from_millis(500));
                continue;
            }

            let connected = unsafe {
                match ConnectNamedPipe(handle, None) {
                    Ok(()) => true,
                    Err(_) => GetLastError() == ERROR_PIPE_CONNECTED,
                }
            };

            if connected && !SHUTDOWN_REQUESTED.load(Ordering::SeqCst) {
                let mut buf = [0u8; 512];
                let mut read = 0u32;
                let ok = unsafe { ReadFile(handle, Some(&mut buf), Some(&mut read), None).is_ok() };
                if ok && read > 0 {
                    let req = String::from_utf8_lossy(&buf[..read as usize]);
                    let resp = format!("{}\n", handle_ipc_command(&req, &state, &events_tx));
                    let mut written = 0u32;
                    unsafe {
                        let _ = WriteFile(handle, Some(resp.as_bytes()), Some(&mut written), None);
                        let _ = FlushFileBuffers(handle);
                    }
                }
            }

            unsafe {
                let _ = DisconnectNamedPipe(handle);
                let _ = CloseHandle(handle);
            }
            let _ = std::ptr::null::<c_void>();
        }
    }
}

#[cfg(not(windows))]
mod ipc {
    use super::{AppEvent, SharedAppState};
    use std::sync::mpsc::Sender;
    use std::sync::{Arc, Mutex};

    pub struct MutexGuard;
    impl MutexGuard {
        pub fn empty() -> Self {
            Self
        }
    }
    pub fn acquire_single_instance(_name: &str) -> Result<Option<MutexGuard>, String> {
        Ok(Some(MutexGuard))
    }
    pub fn install_ctrl_handler() {}
    pub fn send_pipe_command(_command: &str) -> Result<String, String> {
        Err("Windows only".into())
    }
    pub fn run_pipe_server(_state: Arc<Mutex<SharedAppState>>, _events_tx: Sender<AppEvent>) {}
}
