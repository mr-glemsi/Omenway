use omenway::automation::game_detect::{ForegroundAppEvent, GameDetectDecision, GameDetectEngine};
use omenway::automation::hotkeys::{
    classify_hp_wmi_event, is_omen_keyboard_candidate, HotkeyAction,
};
use omenway::automation::hp_services::HpServiceGuard;
use omenway::automation::power_events::{PowerEventController, PowerTransitionAction};
use omenway::config::{
    AppConfig, AppProfileRule, ConfigStore, FanCurvePoint, ProfileId, StorageMode,
};
use omenway::hw::fan_engine::{format_fan_pct_rpm, FanAction, FanControlMode, FanEngine};
use omenway::hw::gpu_display::{self, IdleSafeGpuMonitor, SystemUsageMonitor};
use omenway::hw::keyboard_rgb;
use omenway::hw::power::{self, PowerSource};
use omenway::hw::wmi_bios::{build_color_table, BoardQuirks, HpWmiBios};
use omenway::i18n::{detect_windows_dark_theme, detect_windows_language_code, Translations};
use omenway::tray::{render_tray_icon_bgra, TrayIconState};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[test]
fn live_windows_power_and_battery_readonly_smoke() {
    let active_guid = power::get_active_power_scheme().expect("PowerGetActiveScheme failed");
    assert_eq!(active_guid.len(), 36, "GUID format mismatch: {active_guid}");

    let schemes = power::list_power_schemes().expect("PowerEnumerate failed");
    assert!(!schemes.is_empty(), "Expected at least one Windows power scheme");
    assert!(
        schemes.iter().any(|s| s.active && s.guid == active_guid),
        "Active scheme not marked active in enumerated schemes"
    );

    let (ac_turbo, dc_turbo) =
        power::get_turbo_boost_mode().expect("PERFBOOSTMODE read failed");
    println!("[SMOKE] PowerPlan={active_guid}, schemes={}, Turbo=({ac_turbo:?}/{dc_turbo:?})", schemes.len());

    let bat = power::read_battery_telemetry().expect("Battery telemetry read failed");
    println!(
        "[SMOKE] Battery: source={:?}, pct={:?}%, design={:?}mWh, full={:?}mWh, wear={:?}%, rate={:?}W",
        bat.power_source,
        bat.charge_percent,
        bat.design_capacity_mwh,
        bat.full_charged_capacity_mwh,
        bat.wear_level_pct,
        bat.rate_watts
    );
}

#[test]
fn live_windows_idle_safe_gpu_and_display_readonly_smoke() {
    let gpu_mon = IdleSafeGpuMonitor::new();
    let pnp_state = gpu_mon.probe_power_state();
    println!("[SMOKE] dGPU PnP PowerState (zero-wake) = {pnp_state:?}");

    let panel = gpu_display::query_primary_panel().expect("Display panel query failed");
    assert!(panel.width >= 640 && panel.height >= 480);
    assert!(panel.current_hz >= 40);
    assert!(!panel.supported_hz.is_empty());
    println!(
        "[SMOKE] Panel: {} (internal={}), {}x{} @ {} Hz, supported={:?}",
        panel.device_name, panel.is_internal_panel, panel.width, panel.height, panel.current_hz, panel.supported_hz
    );

    let mut sys = SystemUsageMonitor::new();
    let (cpu_pct, used_gb, total_gb) = sys.sample();
    assert!(cpu_pct >= 0.0 && cpu_pct <= 100.0);
    assert!(total_gb > 1.0 && used_gb > 0.0);
    println!("[SMOKE] System: CPU={cpu_pct:.1}%, RAM={used_gb:.1}/{total_gb:.1} GB");
}

#[test]
fn live_windows_identity_services_hid_i18n_readonly_smoke() {
    let wmi = HpWmiBios::open_and_probe();
    let id = wmi.identity();
    assert!(!id.manufacturer.is_empty());
    assert!(!id.board_id.is_empty());

    let report = wmi.build_diagnostic_report();
    assert!(report.contains("Omenway Diagnostic Report (Privacy-Safe)"));
    // Privacy check: current Windows username must never appear in diagnostic dump
    if let Ok(user) = std::env::var("USERNAME") {
        if user.len() >= 3 {
            assert!(
                !report.to_ascii_lowercase().contains(&user.to_ascii_lowercase()),
                "Privacy leak detected: username appeared in diagnostic report!"
            );
        }
    }
    println!(
        "[SMOKE] Hardware: {} | {} | Board={} | BIOS={} | DesktopGuard={} | WMI={}",
        id.manufacturer, id.model, id.board_id, id.bios_version, id.is_desktop, wmi.is_available()
    );

    let tmp_dir = std::env::temp_dir().join("omenway_smoke_svc");
    let guard = HpServiceGuard::new(&tmp_dir);
    let services = guard.scan();
    println!("[SMOKE] HP Services: {} ({})", guard.summary_line(), services.len());

    let hid = keyboard_rgb::describe_hid_candidates();
    println!("[SMOKE] HID candidates: {}", hid.len());

    let lang = detect_windows_language_code();
    let tr = Translations::load(lang);
    assert_eq!(tr.code, lang);
    let dark = detect_windows_dark_theme();
    println!("[SMOKE] OS Lang={lang}, DarkTheme={dark}");
}

#[test]
fn end_to_end_fan_engine_hysteresis_failsafe_and_profile_switching() {
    let mut cfg = AppConfig::default();
    cfg.profiles.performance.custom_curve_enabled = true;
    cfg.profiles.performance.fan_curve = vec![
        FanCurvePoint { temp_c: 45, speed_pct: 35 },
        FanCurvePoint { temp_c: 65, speed_pct: 60 },
        FanCurvePoint { temp_c: 85, speed_pct: 95 },
    ];
    cfg.sanitize();

    let mut engine = FanEngine::new(
        ProfileId::Performance,
        &cfg.profiles.performance,
        55,
        cfg.advanced.clone(),
    );
    assert_eq!(engine.status().mode, FanControlMode::Curve);

    let t0 = Instant::now();
    // Initial application at Max(55, 65) = 65°C -> 60% -> level 33
    let a0 = engine.evaluate_tick(t0, Some(55), Some(65));
    assert_eq!(
        a0,
        FanAction::SetManualLevel {
            level: 33,
            percent: 60,
            is_watchdog: false,
            from_auto: true,
        }
    );
    assert_eq!(format_fan_pct_rpm(33, 55, 3300), "60% (3300 RPM)");

    // Minor fluctuation (+4°C < +5°C hysteresis) does not trigger fan ramp
    assert_eq!(
        engine.evaluate_tick(t0 + Duration::from_secs(2), Some(69), Some(60)),
        FanAction::None
    );

    // Failsafe at 95°C overrides immediately even during MinFan!
    let _ = engine.set_min_fan(true);
    assert_eq!(
        engine.evaluate_tick(t0 + Duration::from_secs(3), Some(95), Some(70)),
        FanAction::EnterFailsafeMax
    );
    assert!(engine.is_max_fan_latched());

    // Stays in failsafe at 86°C, releases at 85°C
    assert_eq!(
        engine.evaluate_tick(t0 + Duration::from_secs(6), Some(86), Some(70)),
        FanAction::None
    );
    assert_eq!(
        engine.evaluate_tick(t0 + Duration::from_secs(9), Some(85), Some(70)),
        FanAction::ExitFailsafeRestore
    );
    assert!(!engine.status().failsafe_active);
}

#[test]
fn end_to_end_automation_and_config_persistence_pipeline() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("omenway_e2e_{nanos}"));
    let store = ConfigStore::from_dir(dir.clone(), StorageMode::Portable);

    let mut cfg = AppConfig::default();
    cfg.active_profile = ProfileId::Balanced;
    cfg.automation.app_rules.push(AppProfileRule {
        exe_name: "davinci.exe".into(),
        profile: ProfileId::Custom,
        enabled: true,
    });
    store.save(&cfg).expect("Atomic config save failed");
    let reloaded = store.load();
    assert_eq!(reloaded.automation.app_rules.len(), 1);

    // 1. Game detection switches on manual rule, stays active across Alt-Tab, and restores only on process exit
    let mut gd = GameDetectEngine::default();
    let sw = gd.evaluate(
        &ForegroundAppEvent {
            exe_name: "DaVinci.exe".into(),
            is_fullscreen: false,
        },
        &reloaded.automation,
        reloaded.active_profile,
    );
    assert!(matches!(
        sw,
        GameDetectDecision::SwitchProfile {
            profile: ProfileId::Custom,
            ..
        }
    ));
    // Alt-Tab while DaVinci.exe is still running -> stays on Custom
    assert_eq!(
        gd.evaluate(
            &ForegroundAppEvent {
                exe_name: "explorer.exe".into(),
                is_fullscreen: false,
            },
            &reloaded.automation,
            ProfileId::Custom,
        ),
        GameDetectDecision::NoChange
    );
    assert_eq!(
        gd.evaluate_running_processes(
            &["explorer.exe".into(), "DaVinci.exe".into()],
            &reloaded.automation,
            ProfileId::Custom,
        ),
        GameDetectDecision::NoChange
    );
    // Process exits -> restores Balanced
    let rest = gd.evaluate_running_processes(
        &["explorer.exe".into()],
        &reloaded.automation,
        ProfileId::Custom,
    );
    assert_eq!(rest, GameDetectDecision::RestoreProfile(ProfileId::Balanced));

    // 2. AC -> Battery -> AC transition
    let mut pwr = PowerEventController::new(PowerSource::Ac);
    let to_bat = pwr.on_power_source_change(
        PowerSource::Battery,
        &reloaded.automation,
        ProfileId::Balanced,
        Some(144),
        true,
    );
    assert!(matches!(
        to_bat,
        PowerTransitionAction::SwitchToBattery {
            target_profile: ProfileId::Silent,
            switch_60hz: true,
            dim_keyboard: true,
        }
    ));
    let to_ac = pwr.on_power_source_change(
        PowerSource::Ac,
        &reloaded.automation,
        ProfileId::Silent,
        Some(60),
        false,
    );
    assert!(matches!(to_ac, PowerTransitionAction::RestoreAc(_)));

    // 3. 8BD4 RGB + Omen key + Tray icon integrity
    let q = BoardQuirks::for_board("8BD4", "F.32");
    let tbl = build_color_table(&[[225, 29, 72]], 1, q);
    assert_eq!(&tbl[0..4], &[1, 225, 29, 72]);
    assert_eq!(classify_hp_wmi_event(29, 8613), Some(HotkeyAction::OmenKeyPressed));
    assert!(!is_omen_keyboard_candidate(0x2C, 0)); // PrintScreen never hijacked

    let icon = render_tray_icon_bgra(TrayIconState {
        profile: ProfileId::Performance,
        failsafe_active: false,
        live_temp_c: Some(68),
        update_available: true,
    });
    assert_eq!(icon.len(), 32 * 32 * 4);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn exhaustive_profile_and_thermal_mode_transition_matrix() {
    use omenway::config::TurboBoostMode;
    use omenway::hw::fan_engine::MIN_FAN_SAFE_PCT;

    // 1. Verify legacy v3/v4 config migrates cleanly to v5 (Silent/Balanced/Performance = AUTO, all turbo = None)
    let mut legacy = AppConfig::default();
    legacy.schema_version = 3;
    legacy.profiles.silent.custom_curve_enabled = true;
    legacy.profiles.silent.turbo_boost = Some(TurboBoostMode::Disabled);
    legacy.profiles.balanced.custom_curve_enabled = true;
    legacy.profiles.balanced.turbo_boost = Some(TurboBoostMode::Efficient);
    legacy.profiles.performance.custom_curve_enabled = true;
    legacy.profiles.performance.turbo_boost = Some(TurboBoostMode::Aggressive);
    assert!(legacy.migrate_if_needed());
    assert_eq!(legacy.schema_version, 6);
    assert!(!legacy.profiles.silent.custom_curve_enabled);
    assert!(!legacy.profiles.balanced.custom_curve_enabled);
    assert!(!legacy.profiles.performance.custom_curve_enabled);
    assert!(legacy.profiles.custom.custom_curve_enabled);
    assert_eq!(legacy.profiles.silent.turbo_boost, None);
    assert_eq!(legacy.profiles.balanced.turbo_boost, None);
    assert_eq!(legacy.profiles.performance.turbo_boost, None);
    assert_eq!(legacy.profiles.custom.turbo_boost, None);
    assert!(!legacy.migrate_if_needed(), "Migration must be idempotent");

    // 2. Exhaustive 4x4 profile switch matrix at 60°C in AUTO mode (no MANUAL/CURVE confusion, no 0 RPM!)
    let cfg = AppConfig::default();
    let profiles = [
        (ProfileId::Silent, FanControlMode::Auto, 22u8, 12u8),      // 60°C -> 22% (lvl 12 = 1200 RPM)
        (ProfileId::Balanced, FanControlMode::Auto, 45u8, 24u8),    // 60°C -> 45% (lvl 24 = 2400 RPM)
        (ProfileId::Performance, FanControlMode::Auto, 68u8, 37u8), // 60°C -> 68% (lvl 37 = 3700 RPM)
        (ProfileId::Custom, FanControlMode::Curve, 45u8, 24u8),     // 60°C -> 45% (lvl 24 = 2400 RPM)
    ];

    let mut engine = FanEngine::new(ProfileId::Silent, &cfg.profiles.silent, 55, cfg.advanced.clone());
    let mut now = Instant::now();

    for &(from_p, _, _, _) in &profiles {
        let _ = engine.set_profile(from_p, cfg.profiles.get(from_p));
        let _ = engine.evaluate_tick(now, Some(60), Some(49));
        now += Duration::from_secs(1);

        for &(to_p, exp_mode, exp_pct, exp_lvl) in &profiles {
            let act = engine.set_profile(to_p, cfg.profiles.get(to_p));
            assert_eq!(act, FanAction::None, "Switch {from_p:?}->{to_p:?} never emits 0-RPM RestoreBiosAuto");
            assert_eq!(engine.status().mode, exp_mode);

            let tick = engine.evaluate_tick(now, Some(60), Some(49));
            assert_eq!(
                tick,
                FanAction::SetManualLevel {
                    level: exp_lvl,
                    percent: exp_pct,
                    is_watchdog: false,
                    from_auto: false,
                },
                "Switch {from_p:?}->{to_p:?} @ 60°C must immediately apply {exp_pct}% (lvl {exp_lvl})"
            );
            now += Duration::from_secs(1);
        }
    }

    // 3. Thermal override matrix: Auto -> MaxFan -> Auto, MaxFan -> Performance(Auto), MinFan -> Auto
    assert_eq!(engine.set_max_fan(true), FanAction::SetMaxFan(true));
    assert!(engine.is_max_fan_latched());

    // MaxFan -> Performance(AUTO) clears MaxFan first, then immediately drives 68% (lvl 37 @ 60°C) — never 0 RPM!
    assert_eq!(
        engine.set_profile(ProfileId::Performance, &cfg.profiles.performance),
        FanAction::ClearMaxForCurve
    );
    assert_eq!(engine.status().mode, FanControlMode::Auto);
    assert_eq!(
        engine.evaluate_tick(now, Some(60), Some(49)),
        FanAction::SetManualLevel {
            level: 37,
            percent: 68,
            is_watchdog: false,
            from_auto: true,
        }
    );

    // Auto -> MinFan -> Auto resumes Performance's 68% (lvl 37 @ 60°C) immediately
    assert!(matches!(
        engine.set_min_fan(true),
        FanAction::SetManualLevel { percent: MIN_FAN_SAFE_PCT, .. }
    ));
    assert!(engine.is_min_fan_active());
    assert_eq!(engine.set_auto_fan(), FanAction::None);
    assert_eq!(engine.status().mode, FanControlMode::Auto);
    assert_eq!(
        engine.evaluate_tick(now + Duration::from_secs(1), Some(60), Some(49)),
        FanAction::SetManualLevel {
            level: 37,
            percent: 68,
            is_watchdog: false,
            from_auto: false,
        }
    );

    // 4. MaxFan -> Auto button clears MaxFan without 0 RPM stall and resumes Auto profile speed
    assert_eq!(engine.set_max_fan(true), FanAction::SetMaxFan(true));
    assert_eq!(engine.set_auto_fan(), FanAction::ClearMaxForCurve);
    assert_eq!(engine.status().mode, FanControlMode::Auto);
    assert_eq!(
        engine.evaluate_tick(now + Duration::from_secs(2), Some(60), Some(49)),
        FanAction::SetManualLevel {
            level: 37,
            percent: 68,
            is_watchdog: false,
            from_auto: true,
        }
    );

    // 5. Urgent spike (>=78°C or +10°C jump) in AUTO mode bypasses response delay immediately
    assert_eq!(
        engine.evaluate_tick(now + Duration::from_secs(3), Some(80), Some(50)),
        FanAction::SetManualLevel {
            level: 50,
            percent: 92,
            is_watchdog: false,
            from_auto: false,
        }
    );

    // 6. Failsafe at 95°C overrides AUTO and blocks manual overrides until <=85°C
    assert_eq!(
        engine.evaluate_tick(now + Duration::from_secs(4), Some(95), Some(50)),
        FanAction::EnterFailsafeMax
    );
    assert_eq!(engine.set_auto_fan(), FanAction::None);
    assert_eq!(engine.set_max_fan(false), FanAction::None);
    assert_eq!(engine.set_min_fan(true), FanAction::None);
    assert_eq!(
        engine.evaluate_tick(now + Duration::from_secs(6), Some(85), Some(50)),
        FanAction::ExitFailsafeRestore
    );
    assert!(!engine.status().failsafe_active);
}

#[test]
fn live_cpu_and_gpu_temperature_sensors_smoke() {
    let wmi = HpWmiBios::open_and_probe();
    let cpu_t = wmi.get_cpu_temp();
    let gpu_mon = IdleSafeGpuMonitor::new();
    let gpu_state = gpu_mon.probe_power_state();
    let gpu_t = if !gpu_state.is_asleep() {
        gpu_mon.sample_if_awake(false).temp_c
    } else {
        None
    };
    println!("[SMOKE] Live Temps: CPU={cpu_t:?}°C (CoreTemp/ACPI/BIOS), dGPU={gpu_t:?}°C ({gpu_state:?})");
    if let Some(c) = cpu_t {
        assert!((20..=108).contains(&c), "CPU temp out of sane range: {c}");
    }
    if let Some(g) = gpu_t {
        assert!((20..=105).contains(&g), "GPU temp out of sane range: {g}");
    }
}

#[test]
fn stress_600_step_fan_engine_transition_invariants() {
    use omenway::hw::fan_engine::MIN_FAN_SAFE_PCT;

    let cfg = AppConfig::default();
    let max_lvl = 55u8;
    let mut engine = FanEngine::new(
        ProfileId::Balanced,
        &cfg.profiles.balanced,
        max_lvl,
        cfg.advanced.clone(),
    );

    let profiles = [
        ProfileId::Silent,
        ProfileId::Balanced,
        ProfileId::Performance,
        ProfileId::Custom,
    ];
    let temps: [Option<u8>; 12] = [
        Some(38), Some(50), Some(60), Some(68), Some(73), Some(80),
        Some(90), Some(96), Some(88), Some(84), Some(52), None,
    ];

    let mut now = Instant::now();
    let mut seed: u64 = 0x5EED_CAFE_1234_5678;
    let next_u64 = |s: &mut u64| -> u64 {
        *s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        *s
    };

    let mut saw_failsafe = false;
    let mut saw_watchdog = false;
    let mut saw_clear_max = false;

    for step in 0..600usize {
        let r = next_u64(&mut seed);
        let op = (r % 11) as usize;
        let snap = engine.snapshot();

        let action = match op {
            0..=3 => {
                let p = profiles[op];
                engine.set_profile(p, cfg.profiles.get(p))
            }
            4 => engine.set_auto_fan(),
            5 => engine.set_max_fan(true),
            6 => engine.set_max_fan(false),
            7 => engine.set_min_fan(true),
            8 => engine.set_min_fan(false),
            9 => {
                let mut custom_pts = cfg.profiles.custom.fan_curve.clone();
                custom_pts[0].speed_pct = MIN_FAN_SAFE_PCT;
                engine.set_curve(custom_pts, (r >> 8) & 1 == 0)
            }
            _ => {
                // Verify rollback snapshot integrity mid-stream
                engine.restore_snapshot(snap);
                FanAction::None
            }
        };

        if matches!(action, FanAction::ClearMaxForCurve) {
            saw_clear_max = true;
        }
        if let FanAction::SetManualLevel { level, .. } | FanAction::ClearMaxAndSetManual { level, .. } = action {
            assert!(level >= 10, "step {step}: manual level {level} too low (0-RPM stall risk)");
            assert!(level <= max_lvl, "step {step}: manual level {level} exceeds max_lvl {max_lvl}");
        }

        // Advance time (sometimes 2s normal tick, sometimes 50s to exercise watchdog keepalive)
        now += Duration::from_secs(if step % 19 == 0 { 50 } else { 2 });
        let cpu = temps[(r as usize >> 16) % temps.len()];
        let gpu = temps[(r as usize >> 24) % temps.len()];

        let tick_act = engine.evaluate_tick(now, cpu, gpu);
        let st = engine.status();

        match tick_act {
            FanAction::EnterFailsafeMax => {
                saw_failsafe = true;
                assert!(st.failsafe_active);
                assert!(engine.is_max_fan_latched());
                // Failsafe must block manual overrides while active
                assert_eq!(engine.set_auto_fan(), FanAction::None);
                assert_eq!(engine.set_max_fan(false), FanAction::None);
                assert_eq!(engine.set_min_fan(true), FanAction::None);
            }
            FanAction::SetManualLevel { level, is_watchdog, .. } => {
                if is_watchdog {
                    saw_watchdog = true;
                }
                assert!(level >= 10, "step {step}: tick level {level} risks 0-RPM stall on 8BD4");
                assert!(level <= max_lvl, "step {step}: tick level {level} > max_lvl {max_lvl}");
            }
            FanAction::RestoreBiosAuto { .. } => {
                panic!("step {step}: runtime transitions must not emit 0-RPM-prone RestoreBiosAuto");
            }
            _ => {}
        }
    }

    assert!(saw_failsafe, "Stress run must exercise 95C failsafe path");
    assert!(saw_watchdog, "Stress run must exercise 45s watchdog keepalive");
    assert!(saw_clear_max, "Stress run must exercise MaxFan -> Curve/Auto handoff");
}

#[test]
fn config_migration_v1_to_v6_and_user_override_preservation() {
    use omenway::config::TurboBoostMode;

    // v1..=v3 -> v6: resets to AUTO curves and clears hardcoded Turbo Boost overrides
    for old_ver in 1u32..=3u32 {
        let mut cfg = AppConfig::default();
        cfg.schema_version = old_ver;
        cfg.profiles.performance.turbo_boost = Some(TurboBoostMode::Aggressive);
        cfg.profiles.silent.custom_curve_enabled = true;
        assert!(cfg.migrate_if_needed());
        assert_eq!(cfg.schema_version, 6);
        assert!(!cfg.profiles.silent.custom_curve_enabled);
        assert!(!cfg.profiles.balanced.custom_curve_enabled);
        assert!(!cfg.profiles.performance.custom_curve_enabled);
        assert_eq!(cfg.profiles.performance.turbo_boost, None);
        assert!(!cfg.migrate_if_needed());
    }

    // v4 -> v6: preserves user's manual curve toggle while clearing legacy hardcoded Turbo Boost
    let mut v4 = AppConfig::default();
    v4.schema_version = 4;
    v4.profiles.silent.custom_curve_enabled = true;
    v4.profiles.performance.turbo_boost = Some(TurboBoostMode::Aggressive);
    assert!(v4.migrate_if_needed());
    assert_eq!(v4.schema_version, 6);
    assert!(v4.profiles.silent.custom_curve_enabled);
    assert_eq!(v4.profiles.performance.turbo_boost, None);

    // v5 -> v6: preserves user's explicit Turbo Boost choice and Custom curve!
    let mut v5 = AppConfig::default();
    v5.schema_version = 5;
    v5.profiles.performance.turbo_boost = Some(TurboBoostMode::Efficient);
    v5.profiles.custom.fan_curve[0].speed_pct = 37;
    assert!(v5.migrate_if_needed());
    assert_eq!(v5.schema_version, 6);
    assert_eq!(
        v5.profiles.performance.turbo_boost,
        Some(TurboBoostMode::Efficient),
        "v5->v6 must preserve explicit user Turbo Boost selection"
    );
    assert_eq!(
        v5.profiles.custom.fan_curve[0].speed_pct, 37,
        "v5->v6 must preserve user Custom fan curve"
    );
}

#[test]
fn core_temp_shared_memory_parser_handles_corrupt_and_boundary_cores() {
    use omenway::hw::wmi_bios::parse_core_temp_shared_data;

    let mut buf = vec![0u8; 2686];
    buf[1024..1028].copy_from_slice(&100u32.to_le_bytes()); // TjMax = 100
    buf[1536..1540].copy_from_slice(&512u32.to_le_bytes()); // Clamped to 256 cores

    // Mix invalid (NaN, Inf, -5.0, 200.0) with valid (48.4, 54.6)
    let samples = [f32::NAN, f32::INFINITY, -5.0, 200.0, 48.4, 54.6];
    for (i, v) in samples.iter().enumerate() {
        buf[1544 + i * 4..1548 + i * 4].copy_from_slice(&v.to_le_bytes());
    }
    assert_eq!(parse_core_temp_shared_data(&buf), Some(55));

    // All cores NaN -> None
    let mut bad = vec![0u8; 2686];
    bad[1536..1540].copy_from_slice(&4u32.to_le_bytes());
    for i in 0..4 {
        bad[1544 + i * 4..1548 + i * 4].copy_from_slice(&f32::NAN.to_le_bytes());
    }
    assert_eq!(parse_core_temp_shared_data(&bad), None);
}
