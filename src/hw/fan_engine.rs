#![allow(dead_code)]

use crate::config::{AdvancedConfig, FanCurvePoint, ProfileConfig, ProfileId};
use crate::hw::wmi_bios::{FanMode, HpWmiBios, WmiError};
use std::time::{Duration, Instant};

/// Safe minimum manual fan percentage for Min Fan quick mode (avoids 0-RPM stall on V1/8BD4).
pub const MIN_FAN_SAFE_PCT: u8 = 22;
/// Temperature margin below failsafe threshold required to exit emergency Max Fan.
pub const FAILSAFE_RELEASE_MARGIN_C: u8 = 10;
/// Maximum WMI ceiling when requesting 100% speed (BIOS clamps to actual hardware ceiling).
pub const WMI_LEVEL_CEILING: u8 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FanControlMode {
    /// Automatic profile fan control: drives each profile's built-in Silent/Balanced/Performance curve
    /// safely via EC fan levels (avoids 0-RPM stalls and 120s manual floor latches on Victus-S/8BD4).
    Auto,
    /// User-edited custom fan curve (`MANUAL` / `Enable Custom Curve`) driven via `SetFanLevel`.
    Curve,
    /// Quick mode: hardware Max Fan (`SetFanMax(true)`).
    MaxFan,
    /// Quick mode: quiet minimum safe fan floor (`MIN_FAN_SAFE_PCT`).
    MinFan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FanEngineStatus {
    pub mode: FanControlMode,
    pub failsafe_active: bool,
    pub trigger_temp_c: u8,
    pub effective_temp_c: u8,
    pub target_percent: u8,
    pub target_wmi_level: u8,
    pub max_fan_level: u8,
    pub watchdog_active: bool,
}

/// Pure, hardware-independent decision output from a single fan engine evaluation tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FanAction {
    None,
    EnterFailsafeMax,
    ExitFailsafeRestore,
    SetMaxFan(bool),
    ClearMaxForCurve,
    SetManualLevel { level: u8, percent: u8, is_watchdog: bool, from_auto: bool },
    ClearMaxAndSetManual { level: u8, percent: u8 },
    RestoreBiosAuto { fan_mode: FanMode, was_max: bool, was_manual: bool },
}

/// Maps 0..=100% into the BIOS WMI fan level scale (`0..=max_fan_level`).
/// Clamping 100% to `max_fan_level` (e.g. `55` on V1 / `8BD4`, `100` on V2) avoids sending
/// out-of-range `100` krpm values that can trigger EC `HasMaxFanFreeze` latches on V1 boards.
pub fn percent_to_wmi_level(percent: u8, max_fan_level: u8) -> u8 {
    let pct = percent.min(100);
    let max_lvl = max_fan_level.clamp(1, WMI_LEVEL_CEILING);
    if pct >= 100 {
        return max_lvl;
    }
    ((u16::from(pct) * u16::from(max_lvl)) / 100) as u8
}

/// Converts a raw WMI level into a 0..=100 percentage given the board's `max_fan_level`.
pub fn wmi_level_to_percent(level: u8, max_fan_level: u8) -> u8 {
    let max_lvl = max_fan_level.clamp(1, WMI_LEVEL_CEILING);
    ((u16::from(level) * 100) / u16::from(max_lvl)).min(100) as u8
}

/// Formats fan speed in user-friendly `% (RPM)` format required by the UI spec.
pub fn format_fan_pct_rpm(level: u8, max_fan_level: u8, rpm: u16) -> String {
    let pct = wmi_level_to_percent(level, max_fan_level);
    format!("{pct}% ({rpm} RPM)")
}

/// Computes `Max(CPU, GPU)` trigger temperature while ignoring missing/sleeping sensors.
pub fn trigger_temperature(cpu_temp_c: Option<u8>, gpu_temp_c: Option<u8>) -> Option<u8> {
    match (cpu_temp_c, gpu_temp_c) {
        (Some(c), Some(g)) => Some(c.max(g)),
        (Some(c), None) => Some(c),
        (None, Some(g)) => Some(g),
        (None, None) => None,
    }
}

/// Piecewise linear interpolation over a sorted fan curve.
pub fn evaluate_curve(points: &[FanCurvePoint], temp_c: u8) -> u8 {
    if points.is_empty() {
        return 50;
    }
    if temp_c <= points[0].temp_c {
        return points[0].speed_pct.min(100);
    }
    let last = &points[points.len() - 1];
    if temp_c >= last.temp_c {
        return last.speed_pct.min(100);
    }
    for win in points.windows(2) {
        let (a, b) = (&win[0], &win[1]);
        if temp_c >= a.temp_c && temp_c <= b.temp_c {
            if b.temp_c == a.temp_c {
                return b.speed_pct.min(100);
            }
            let span = f32::from(b.temp_c - a.temp_c);
            let frac = f32::from(temp_c - a.temp_c) / span;
            let pct = f32::from(a.speed_pct) + frac * (f32::from(b.speed_pct) - f32::from(a.speed_pct));
            return pct.round().clamp(0.0, 100.0) as u8;
        }
    }
    last.speed_pct.min(100)
}

/// Snapshot of mutable `FanEngine` state for rollback if a WMI hardware write fails.
#[derive(Debug, Clone)]
pub struct FanEngineSnapshot {
    mode: FanControlMode,
    active_profile: ProfileId,
    profile_curve_enabled: bool,
    curve: Vec<FanCurvePoint>,
    effective_temp_c: Option<u8>,
    pending_since: Option<(Instant, bool)>,
    last_applied_percent: u8,
    last_applied_level: u8,
    last_wmi_write: Option<Instant>,
    max_fan_hardware_latched: bool,
    needs_software_handoff: bool,
}

/// Stateful fan curve controller with wide hysteresis, response delay, BIOS watchdog,
/// and 95°C thermal failsafe override.
pub struct FanEngine {
    mode: FanControlMode,
    active_profile: ProfileId,
    profile_curve_enabled: bool,
    curve: Vec<FanCurvePoint>,
    max_fan_level: u8,
    advanced: AdvancedConfig,

    failsafe_active: bool,
    effective_temp_c: Option<u8>,
    pending_since: Option<(Instant, bool)>, // (started_at, is_rising)
    last_trigger_temp_c: u8,
    last_applied_percent: u8,
    last_applied_level: u8,
    last_wmi_write: Option<Instant>,
    max_fan_hardware_latched: bool,
    needs_software_handoff: bool,
}

impl FanEngine {
    pub fn new(
        profile: ProfileId,
        profile_cfg: &ProfileConfig,
        max_fan_level: u8,
        advanced: AdvancedConfig,
    ) -> Self {
        let mode = if profile_cfg.custom_curve_enabled {
            FanControlMode::Curve
        } else {
            FanControlMode::Auto
        };
        let resolved_max = advanced
            .max_fan_level_override
            .unwrap_or(max_fan_level)
            .clamp(30, WMI_LEVEL_CEILING);
        Self {
            mode,
            active_profile: profile,
            profile_curve_enabled: profile_cfg.custom_curve_enabled,
            curve: profile_cfg.fan_curve.clone(),
            max_fan_level: resolved_max,
            advanced,
            failsafe_active: false,
            effective_temp_c: None,
            pending_since: None,
            last_trigger_temp_c: 0,
            last_applied_percent: 0,
            last_applied_level: 0,
            last_wmi_write: None,
            max_fan_hardware_latched: false,
            needs_software_handoff: profile_cfg.custom_curve_enabled,
        }
    }

    pub fn snapshot(&self) -> FanEngineSnapshot {
        FanEngineSnapshot {
            mode: self.mode,
            active_profile: self.active_profile,
            profile_curve_enabled: self.profile_curve_enabled,
            curve: self.curve.clone(),
            effective_temp_c: self.effective_temp_c,
            pending_since: self.pending_since,
            last_applied_percent: self.last_applied_percent,
            last_applied_level: self.last_applied_level,
            last_wmi_write: self.last_wmi_write,
            max_fan_hardware_latched: self.max_fan_hardware_latched,
            needs_software_handoff: self.needs_software_handoff,
        }
    }

    pub fn restore_snapshot(&mut self, snap: FanEngineSnapshot) {
        self.mode = snap.mode;
        self.active_profile = snap.active_profile;
        self.profile_curve_enabled = snap.profile_curve_enabled;
        self.curve = snap.curve;
        self.effective_temp_c = snap.effective_temp_c;
        self.pending_since = snap.pending_since;
        self.last_applied_percent = snap.last_applied_percent;
        self.last_applied_level = snap.last_applied_level;
        self.last_wmi_write = snap.last_wmi_write;
        self.max_fan_hardware_latched = snap.max_fan_hardware_latched;
        self.needs_software_handoff = snap.needs_software_handoff;
    }

    pub fn status(&self) -> FanEngineStatus {
        FanEngineStatus {
            mode: self.mode,
            failsafe_active: self.failsafe_active,
            trigger_temp_c: self.last_trigger_temp_c,
            effective_temp_c: self.effective_temp_c.unwrap_or(self.last_trigger_temp_c),
            target_percent: self.last_applied_percent,
            target_wmi_level: self.last_applied_level,
            max_fan_level: self.max_fan_level,
            watchdog_active: !self.failsafe_active,
        }
    }

    /// Returns true when the fan engine is actively driving a temperature curve (either `Auto` built-in
    /// profile curve or user `Curve` / MANUAL mode).
    pub fn is_auto_or_curve_active(&self) -> bool {
        matches!(self.mode, FanControlMode::Auto | FanControlMode::Curve) && !self.failsafe_active
    }

    fn default_curve_for_profile(profile: ProfileId) -> Vec<FanCurvePoint> {
        match profile {
            ProfileId::Silent => ProfileConfig::silent_default().fan_curve,
            ProfileId::Balanced => ProfileConfig::balanced_default().fan_curve,
            ProfileId::Performance => ProfileConfig::performance_default().fan_curve,
            ProfileId::Custom => ProfileConfig::custom_default().fan_curve,
        }
    }

    pub fn is_max_fan_latched(&self) -> bool {
        self.max_fan_hardware_latched || self.failsafe_active || self.mode == FanControlMode::MaxFan
    }

    pub fn is_min_fan_active(&self) -> bool {
        self.mode == FanControlMode::MinFan && !self.failsafe_active
    }

    pub fn is_curve_active(&self) -> bool {
        self.mode == FanControlMode::Curve && !self.failsafe_active
    }

    pub fn is_manual_override_active(&self) -> bool {
        matches!(self.mode, FanControlMode::MaxFan | FanControlMode::MinFan)
    }

    pub fn update_advanced(&mut self, advanced: AdvancedConfig, board_default_max_level: u8) {
        self.max_fan_level = advanced
            .max_fan_level_override
            .unwrap_or(board_default_max_level)
            .clamp(30, WMI_LEVEL_CEILING);
        self.advanced = advanced;
        // Force immediate re-evaluation on next tick if running a curve/min-fan so scale changes take effect.
        self.effective_temp_c = None;
        self.pending_since = None;
        self.last_wmi_write = None;
    }

    pub fn set_profile(&mut self, profile: ProfileId, cfg: &ProfileConfig) -> FanAction {
        let prev_mode = self.mode;
        let was_max = self.max_fan_hardware_latched || prev_mode == FanControlMode::MaxFan;
        self.active_profile = profile;
        self.profile_curve_enabled = cfg.custom_curve_enabled;
        self.curve = cfg.fan_curve.clone();
        self.pending_since = None;
        self.effective_temp_c = None;
        self.last_wmi_write = None;

        if self.failsafe_active {
            // Keep failsafe active until temperature drops to safe band.
            return FanAction::None;
        }

        self.mode = if cfg.custom_curve_enabled {
            FanControlMode::Curve
        } else {
            FanControlMode::Auto
        };
        self.needs_software_handoff = was_max;
        if was_max {
            self.max_fan_hardware_latched = false;
            return FanAction::ClearMaxForCurve;
        }
        FanAction::None
    }

    pub fn set_curve(&mut self, curve: Vec<FanCurvePoint>, enable_curve: bool) -> FanAction {
        let prev_mode = self.mode;
        let was_max = self.max_fan_hardware_latched || prev_mode == FanControlMode::MaxFan;
        self.curve = curve;
        self.profile_curve_enabled = enable_curve;
        self.pending_since = None;
        self.effective_temp_c = None;
        self.last_wmi_write = None;
        if enable_curve && !self.failsafe_active {
            self.mode = FanControlMode::Curve;
            self.needs_software_handoff = was_max;
            if was_max {
                self.max_fan_hardware_latched = false;
                return FanAction::ClearMaxForCurve;
            }
        }
        FanAction::None
    }

    pub fn set_auto_fan(&mut self) -> FanAction {
        let prev_mode = self.mode;
        let was_max = self.max_fan_hardware_latched || prev_mode == FanControlMode::MaxFan;
        self.profile_curve_enabled = false;
        self.pending_since = None;
        self.effective_temp_c = None;
        self.last_wmi_write = None;
        if self.failsafe_active {
            return FanAction::None;
        }
        self.max_fan_hardware_latched = false;
        self.needs_software_handoff = was_max;
        self.mode = FanControlMode::Auto;
        if was_max {
            FanAction::ClearMaxForCurve
        } else {
            FanAction::None
        }
    }

    pub fn set_max_fan(&mut self, enabled: bool) -> FanAction {
        if enabled {
            self.mode = FanControlMode::MaxFan;
            self.max_fan_hardware_latched = true;
            self.needs_software_handoff = false;
            self.last_applied_percent = 100;
            self.last_applied_level = WMI_LEVEL_CEILING;
            self.last_wmi_write = Some(Instant::now());
            FanAction::SetMaxFan(true)
        } else {
            // Never allow disabling hardware Max Fan while 95°C thermal failsafe is active.
            if self.failsafe_active {
                return FanAction::None;
            }
            let was_max = self.max_fan_hardware_latched || self.mode == FanControlMode::MaxFan;
            self.max_fan_hardware_latched = false;
            self.pending_since = None;
            self.effective_temp_c = None;
            self.last_wmi_write = None;
            self.mode = if self.profile_curve_enabled {
                FanControlMode::Curve
            } else {
                FanControlMode::Auto
            };
            self.needs_software_handoff = was_max;
            if was_max {
                FanAction::ClearMaxForCurve
            } else {
                FanAction::None
            }
        }
    }

    pub fn set_min_fan(&mut self, enabled: bool) -> FanAction {
        if self.failsafe_active {
            return FanAction::None;
        }
        if enabled {
            let prev_mode = self.mode;
            let was_max = self.max_fan_hardware_latched || prev_mode == FanControlMode::MaxFan;
            let from_auto = prev_mode == FanControlMode::Auto;
            self.max_fan_hardware_latched = false;
            self.needs_software_handoff = false;
            self.mode = FanControlMode::MinFan;
            let level = percent_to_wmi_level(MIN_FAN_SAFE_PCT, self.max_fan_level);
            self.last_applied_percent = MIN_FAN_SAFE_PCT;
            self.last_applied_level = level;
            self.last_wmi_write = Some(Instant::now());
            if was_max {
                FanAction::ClearMaxAndSetManual {
                    level,
                    percent: MIN_FAN_SAFE_PCT,
                }
            } else {
                FanAction::SetManualLevel {
                    level,
                    percent: MIN_FAN_SAFE_PCT,
                    is_watchdog: false,
                    from_auto,
                }
            }
        } else {
            self.pending_since = None;
            self.effective_temp_c = None;
            self.last_wmi_write = None;
            self.needs_software_handoff = false;
            self.mode = if self.profile_curve_enabled {
                FanControlMode::Curve
            } else {
                FanControlMode::Auto
            };
            FanAction::None
        }
    }

    /// Evaluates one periodic tick using `Max(cpu_temp_c, gpu_temp_c)` and returns the action to execute.
    pub fn evaluate_tick(
        &mut self,
        now: Instant,
        cpu_temp_c: Option<u8>,
        gpu_temp_c: Option<u8>,
    ) -> FanAction {
        let trigger = trigger_temperature(cpu_temp_c, gpu_temp_c);
        if let Some(t) = trigger {
            self.last_trigger_temp_c = t;
        }

        // 1. Thermal Failsafe (highest priority — overrides low curves and Min Fan!)
        let failsafe_thresh = self.advanced.failsafe_temp_c;
        let failsafe_release = failsafe_thresh.saturating_sub(FAILSAFE_RELEASE_MARGIN_C);

        if let Some(temp) = trigger {
            if !self.failsafe_active && temp >= failsafe_thresh {
                self.failsafe_active = true;
                self.max_fan_hardware_latched = true;
                self.last_applied_percent = 100;
                self.last_applied_level = WMI_LEVEL_CEILING;
                self.pending_since = None;
                return FanAction::EnterFailsafeMax;
            }
            if self.failsafe_active {
                if temp <= failsafe_release {
                    self.failsafe_active = false;
                    self.max_fan_hardware_latched = self.mode == FanControlMode::MaxFan;
                    self.effective_temp_c = None;
                    self.last_wmi_write = None;
                    if self.mode == FanControlMode::Curve {
                        self.needs_software_handoff = true;
                    }
                    return FanAction::ExitFailsafeRestore;
                }
                return FanAction::None;
            }
        } else if self.failsafe_active {
            return FanAction::None;
        }

        let watchdog_interval = Duration::from_secs(u64::from(self.advanced.watchdog_interval_secs));

        match self.mode {
            FanControlMode::MaxFan => {
                // Periodically refresh MaxFan so HP BIOS countdown never silently drops back to Auto.
                let due = self
                    .last_wmi_write
                    .map(|t| now.duration_since(t) >= watchdog_interval)
                    .unwrap_or(true);
                if due {
                    self.last_wmi_write = Some(now);
                    FanAction::SetMaxFan(true)
                } else {
                    FanAction::None
                }
            }

            FanControlMode::MinFan => {
                let level = percent_to_wmi_level(MIN_FAN_SAFE_PCT, self.max_fan_level);
                let due = self
                    .last_wmi_write
                    .map(|t| now.duration_since(t) >= watchdog_interval)
                    .unwrap_or(true);
                if due {
                    let is_wd = self.last_wmi_write.is_some();
                    self.last_wmi_write = Some(now);
                    self.last_applied_percent = MIN_FAN_SAFE_PCT;
                    self.last_applied_level = level;
                    FanAction::SetManualLevel {
                        level,
                        percent: MIN_FAN_SAFE_PCT,
                        is_watchdog: is_wd,
                        from_auto: false,
                    }
                } else {
                    FanAction::None
                }
            }

            FanControlMode::Auto | FanControlMode::Curve => {
                let auto_curve;
                let active_curve: &[FanCurvePoint] = if self.mode == FanControlMode::Auto {
                    auto_curve = Self::default_curve_for_profile(self.active_profile);
                    &auto_curve
                } else {
                    &self.curve
                };
                let temp = match trigger {
                    Some(t) => t,
                    None => {
                        // Initial entry with unavailable sensors: apply a safe 55°C baseline immediately
                        // rather than leaving fans untouched in whatever previous state they were in.
                        if self.effective_temp_c.is_none() {
                            55
                        } else {
                            // Keep watchdog alive if we already have an applied level.
                            if self.last_applied_level > 0 {
                                let due = self
                                    .last_wmi_write
                                    .map(|t| now.duration_since(t) >= watchdog_interval)
                                    .unwrap_or(false);
                                if due {
                                    self.last_wmi_write = Some(now);
                                    return FanAction::SetManualLevel {
                                        level: self.last_applied_level,
                                        percent: self.last_applied_percent,
                                        is_watchdog: true,
                                        from_auto: false,
                                    };
                                }
                            }
                            return FanAction::None;
                        }
                    }
                };

                // Initial curve application immediately on entering Auto or Curve mode.
                let Some(eff_temp) = self.effective_temp_c else {
                    self.effective_temp_c = Some(temp);
                    let pct = evaluate_curve(active_curve, temp);
                    let lvl = percent_to_wmi_level(pct, self.max_fan_level);
                    let from_auto = std::mem::take(&mut self.needs_software_handoff);
                    self.last_applied_percent = pct;
                    self.last_applied_level = lvl;
                    self.last_wmi_write = Some(now);
                    return FanAction::SetManualLevel {
                        level: lvl,
                        percent: pct,
                        is_watchdog: false,
                        from_auto,
                    };
                };

                // Wide asymmetric hysteresis check (+up_c / -down_c)
                let rising = temp >= eff_temp.saturating_add(self.advanced.hysteresis_up_c);
                let falling = temp <= eff_temp.saturating_sub(self.advanced.hysteresis_down_c);

                if rising || falling {
                    // Bypass response delay on steep upward thermal spikes (>= +10°C jump) or hot temps (>= 78°C)
                    // so sudden CPU/GPU load ramps fans immediately instead of lagging 4–6 seconds.
                    let urgent_rise = rising && (temp >= 78 || temp.saturating_sub(eff_temp) >= 10);
                    let delay = if urgent_rise {
                        Duration::ZERO
                    } else {
                        Duration::from_secs(u64::from(self.advanced.response_delay_secs))
                    };
                    match self.pending_since {
                        Some((started, was_rising)) if was_rising == rising => {
                            if now.duration_since(started) >= delay {
                                self.pending_since = None;
                                self.effective_temp_c = Some(temp);
                                let pct = evaluate_curve(active_curve, temp);
                                let lvl = percent_to_wmi_level(pct, self.max_fan_level);
                                if lvl != self.last_applied_level || self.last_wmi_write.is_none() {
                                    self.last_applied_percent = pct;
                                    self.last_applied_level = lvl;
                                    self.last_wmi_write = Some(now);
                                    return FanAction::SetManualLevel {
                                        level: lvl,
                                        percent: pct,
                                        is_watchdog: false,
                                        from_auto: false,
                                    };
                                }
                            }
                        }
                        _ => {
                            if delay.is_zero() {
                                self.pending_since = None;
                                self.effective_temp_c = Some(temp);
                                let pct = evaluate_curve(active_curve, temp);
                                let lvl = percent_to_wmi_level(pct, self.max_fan_level);
                                self.last_applied_percent = pct;
                                self.last_applied_level = lvl;
                                self.last_wmi_write = Some(now);
                                return FanAction::SetManualLevel {
                                    level: lvl,
                                    percent: pct,
                                    is_watchdog: false,
                                    from_auto: false,
                                };
                            } else {
                                self.pending_since = Some((now, rising));
                            }
                        }
                    }
                } else {
                    // Temperature returned inside hysteresis deadband: cancel pending ramp.
                    self.pending_since = None;
                }

                // BIOS watchdog keepalive (every 30–60s so HP BIOS does not revert after ~120s)
                let watchdog_due = self
                    .last_wmi_write
                    .map(|t| now.duration_since(t) >= watchdog_interval)
                    .unwrap_or(true);
                if watchdog_due {
                    self.last_wmi_write = Some(now);
                    return FanAction::SetManualLevel {
                        level: self.last_applied_level,
                        percent: self.last_applied_percent,
                        is_watchdog: true,
                        from_auto: false,
                    };
                }

                FanAction::None
            }
        }
    }

    /// Executes a `FanAction` against `HpWmiBios` safely and tolerantly.
    pub fn apply_action(&mut self, action: FanAction, wmi: &HpWmiBios) -> Result<(), WmiError> {
        if !wmi.is_available() {
            return Ok(());
        }
        let target_mode = profile_to_fan_mode(self.active_profile);
        match action {
            FanAction::None => Ok(()),
            FanAction::EnterFailsafeMax => {
                // Prefer hardware Max Fan; fallback to board's max_fan_level if MaxFan is refused.
                if wmi.set_fan_max(true).is_err() {
                    wmi.set_fan_level(self.max_fan_level, self.max_fan_level)?;
                }
                Ok(())
            }
            FanAction::ExitFailsafeRestore => match self.mode {
                FanControlMode::MaxFan => Ok(()),
                FanControlMode::Auto | FanControlMode::Curve => {
                    wmi.unstick_high_rpm_latch(target_mode, None)
                }
                FanControlMode::MinFan => {
                    let level = percent_to_wmi_level(MIN_FAN_SAFE_PCT, self.max_fan_level);
                    wmi.unstick_high_rpm_latch(target_mode, Some(level))
                }
            },
            FanAction::SetMaxFan(enabled) => {
                if enabled {
                    if wmi.set_fan_max(true).is_err() {
                        wmi.set_fan_level(self.max_fan_level, self.max_fan_level)?;
                    }
                    Ok(())
                } else {
                    wmi.restore_auto_fan_mode(target_mode, true, false)
                }
            }
            FanAction::ClearMaxForCurve => wmi.clear_max_for_curve(target_mode),
            FanAction::SetManualLevel { level, .. } => wmi.set_fan_level(level, level),
            FanAction::ClearMaxAndSetManual { level, .. } => {
                wmi.unstick_high_rpm_latch(target_mode, Some(level))
            }
            FanAction::RestoreBiosAuto {
                fan_mode,
                was_max,
                was_manual,
            } => wmi.restore_auto_fan_mode(fan_mode, was_max, was_manual),
        }
    }
}

pub fn profile_to_fan_mode(profile: ProfileId) -> FanMode {
    match profile {
        ProfileId::Silent => FanMode::Cool,
        ProfileId::Balanced | ProfileId::Custom => FanMode::Default,
        ProfileId::Performance => FanMode::Performance,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_curve() -> Vec<FanCurvePoint> {
        vec![
            FanCurvePoint { temp_c: 45, speed_pct: 30 },
            FanCurvePoint { temp_c: 65, speed_pct: 50 },
            FanCurvePoint { temp_c: 85, speed_pct: 90 },
        ]
    }

    #[test]
    fn linear_curve_interpolation_and_clamping() {
        let curve = sample_curve();
        assert_eq!(evaluate_curve(&curve, 30), 30);
        assert_eq!(evaluate_curve(&curve, 45), 30);
        assert_eq!(evaluate_curve(&curve, 55), 40);
        assert_eq!(evaluate_curve(&curve, 75), 70);
        assert_eq!(evaluate_curve(&curve, 95), 90);
    }

    #[test]
    fn percent_wmi_level_mapping_and_formatting() {
        assert_eq!(percent_to_wmi_level(0, 55), 0);
        assert_eq!(percent_to_wmi_level(50, 55), 27);
        assert_eq!(percent_to_wmi_level(100, 55), 55);
        assert_eq!(percent_to_wmi_level(100, 100), 100);
        assert_eq!(format_fan_pct_rpm(27, 55, 2700), "49% (2700 RPM)");
    }

    #[test]
    fn wide_hysteresis_and_response_delay_prevent_sawtooth() {
        let mut cfg = ProfileConfig::custom_default();
        cfg.fan_curve = sample_curve();
        let adv = AdvancedConfig {
            hysteresis_up_c: 5,
            hysteresis_down_c: 7,
            response_delay_secs: 3,
            watchdog_interval_secs: 45,
            failsafe_temp_c: 95,
            ..AdvancedConfig::default()
        };
        let mut engine = FanEngine::new(ProfileId::Custom, &cfg, 55, adv);
        let t0 = Instant::now();

        // First tick at 55°C applies immediately (40%)
        let a0 = engine.evaluate_tick(t0, Some(55), Some(50));
        assert!(matches!(a0, FanAction::SetManualLevel { percent: 40, is_watchdog: false, .. }));

        // +3°C jitter (58°C < 55+5) -> ignored
        assert_eq!(engine.evaluate_tick(t0 + Duration::from_secs(1), Some(58), None), FanAction::None);

        // +5°C rise (60°C) starts 3s delay timer -> not applied yet
        assert_eq!(engine.evaluate_tick(t0 + Duration::from_secs(2), Some(60), None), FanAction::None);
        assert_eq!(engine.evaluate_tick(t0 + Duration::from_secs(4), Some(60), None), FanAction::None);

        // After 3s elapsed -> applies new curve speed at 60°C (45%)
        let a_rise = engine.evaluate_tick(t0 + Duration::from_secs(5), Some(60), None);
        assert!(matches!(a_rise, FanAction::SetManualLevel { percent: 45, is_watchdog: false, .. }));

        // -5°C drop (55°C > 60-7) -> inside asymmetric down-hysteresis, stays at 45%
        assert_eq!(engine.evaluate_tick(t0 + Duration::from_secs(10), Some(55), None), FanAction::None);

        // Watchdog triggers after 45s from last write (t0 + 5 + 45 = t0 + 50)
        let a_wd = engine.evaluate_tick(t0 + Duration::from_secs(50), Some(56), None);
        assert!(matches!(a_wd, FanAction::SetManualLevel { percent: 45, is_watchdog: true, .. }));
    }

    #[test]
    fn thermal_failsafe_overrides_low_curve_and_releases_safely() {
        let mut cfg = ProfileConfig::custom_default();
        cfg.fan_curve = vec![FanCurvePoint { temp_c: 90, speed_pct: 25 }];
        let mut engine = FanEngine::new(ProfileId::Custom, &cfg, 55, AdvancedConfig::default());
        let t0 = Instant::now();

        let _ = engine.evaluate_tick(t0, Some(60), None);
        // GPU hits 95°C -> Max(CPU=70, GPU=95) triggers failsafe immediately!
        assert_eq!(
            engine.evaluate_tick(t0 + Duration::from_secs(1), Some(70), Some(95)),
            FanAction::EnterFailsafeMax
        );
        assert!(engine.status().failsafe_active);

        // Still 89°C -> stays in failsafe (must cool down to <= 85°C)
        assert_eq!(
            engine.evaluate_tick(t0 + Duration::from_secs(5), Some(89), Some(88)),
            FanAction::None
        );

        // Drops to 84°C -> exits failsafe safely
        assert_eq!(
            engine.evaluate_tick(t0 + Duration::from_secs(10), Some(84), Some(80)),
            FanAction::ExitFailsafeRestore
        );
        assert!(!engine.status().failsafe_active);
    }

    #[test]
    fn max_fan_watchdog_refreshes_and_min_fan_clears_max_atomically() {
        let mut cfg = ProfileConfig::balanced_default();
        cfg.custom_curve_enabled = false;
        let adv = AdvancedConfig {
            watchdog_interval_secs: 45,
            ..AdvancedConfig::default()
        };
        let mut engine = FanEngine::new(ProfileId::Balanced, &cfg, 55, adv);

        assert_eq!(engine.set_max_fan(true), FanAction::SetMaxFan(true));
        assert!(engine.status().watchdog_active);
        assert!(engine.is_manual_override_active());

        // Switching directly from MaxFan -> MinFan clears MaxFan and writes manual level together
        let min_act = engine.set_min_fan(true);
        assert!(matches!(
            min_act,
            FanAction::ClearMaxAndSetManual {
                percent: MIN_FAN_SAFE_PCT,
                ..
            }
        ));
        assert!(engine.is_min_fan_active());
        assert!(!engine.is_max_fan_latched());

        // Switching MinFan -> Auto hands back to Auto profile curve cleanly (never 0 RPM stall)
        assert_eq!(engine.set_min_fan(false), FanAction::None);
        assert_eq!(engine.status().mode, FanControlMode::Auto);
    }

    #[test]
    fn custom_curve_restores_after_max_fan_and_failsafe_blocks_manual_off() {
        let mut cfg = ProfileConfig::custom_default();
        cfg.fan_curve = sample_curve();
        let mut engine = FanEngine::new(ProfileId::Custom, &cfg, 55, AdvancedConfig::default());

        // MaxFan ON -> OFF on Custom profile returns to Curve (not Auto!) with ClearMaxForCurve
        assert_eq!(engine.set_max_fan(true), FanAction::SetMaxFan(true));
        assert_eq!(engine.set_max_fan(false), FanAction::ClearMaxForCurve);
        assert!(engine.is_curve_active());

        // set_curve while MaxFan is active returns ClearMaxForCurve instead of leaving MaxFan latched
        assert_eq!(engine.set_max_fan(true), FanAction::SetMaxFan(true));
        assert_eq!(engine.set_curve(sample_curve(), true), FanAction::ClearMaxForCurve);
        assert!(engine.is_curve_active());
        assert!(!engine.is_max_fan_latched());

        // Failsafe blocks manual set_max_fan(false)
        let t0 = Instant::now();
        assert_eq!(engine.evaluate_tick(t0, Some(96), None), FanAction::EnterFailsafeMax);
        assert_eq!(engine.set_max_fan(false), FanAction::None);
        assert!(engine.is_max_fan_latched());
    }
}
