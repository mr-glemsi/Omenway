#![allow(dead_code)]

use crate::config::{AutomationConfig, ProfileId};
use crate::hw::power::PowerSource;

/// Snapshot of user settings prior to switching onto battery power,
/// restored automatically when AC power is reconnected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SavedAcSnapshot {
    pub profile: ProfileId,
    pub refresh_rate_hz: Option<u32>,
    pub keyboard_light_on: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerTransitionAction {
    None,
    SwitchToBattery {
        target_profile: ProfileId,
        switch_60hz: bool,
        dim_keyboard: bool,
    },
    RestoreAc(SavedAcSnapshot),
}

/// Event-driven AC/DC state machine (driven by `WM_POWERBROADCAST` — zero polling).
#[derive(Debug, Default)]
pub struct PowerEventController {
    last_source: Option<PowerSource>,
    saved_ac: Option<SavedAcSnapshot>,
}

impl PowerEventController {
    pub fn new(initial_source: PowerSource) -> Self {
        Self {
            last_source: Some(initial_source),
            saved_ac: None,
        }
    }

    pub fn on_power_source_change(
        &mut self,
        new_source: PowerSource,
        cfg: &AutomationConfig,
        current_profile: ProfileId,
        current_hz: Option<u32>,
        current_kbd_on: bool,
    ) -> PowerTransitionAction {
        if !cfg.ac_dc_auto_switch || new_source == PowerSource::Unknown {
            self.last_source = Some(new_source);
            return PowerTransitionAction::None;
        }
        if self.last_source == Some(new_source) {
            return PowerTransitionAction::None;
        }
        self.last_source = Some(new_source);

        match new_source {
            PowerSource::Battery => {
                if self.saved_ac.is_none() {
                    self.saved_ac = Some(SavedAcSnapshot {
                        profile: current_profile,
                        refresh_rate_hz: current_hz,
                        keyboard_light_on: current_kbd_on,
                    });
                }
                PowerTransitionAction::SwitchToBattery {
                    target_profile: ProfileId::Silent,
                    switch_60hz: cfg.dc_switch_to_60hz,
                    dim_keyboard: cfg.dc_dim_keyboard,
                }
            }
            PowerSource::Ac => {
                if let Some(snap) = self.saved_ac.take() {
                    PowerTransitionAction::RestoreAc(snap)
                } else {
                    PowerTransitionAction::None
                }
            }
            PowerSource::Unknown => PowerTransitionAction::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ac_to_battery_and_back_restores_previous_state() {
        let cfg = AutomationConfig::default();
        let mut ctrl = PowerEventController::new(PowerSource::Ac);

        let dc = ctrl.on_power_source_change(
            PowerSource::Battery,
            &cfg,
            ProfileId::Performance,
            Some(144),
            true,
        );
        assert_eq!(
            dc,
            PowerTransitionAction::SwitchToBattery {
                target_profile: ProfileId::Silent,
                switch_60hz: true,
                dim_keyboard: true,
            }
        );

        // Duplicate battery event is a no-op
        assert_eq!(
            ctrl.on_power_source_change(PowerSource::Battery, &cfg, ProfileId::Silent, Some(60), false),
            PowerTransitionAction::None
        );

        // Plugging AC back restores Performance + 144Hz + Keyboard ON
        let ac = ctrl.on_power_source_change(
            PowerSource::Ac,
            &cfg,
            ProfileId::Silent,
            Some(60),
            false,
        );
        assert_eq!(
            ac,
            PowerTransitionAction::RestoreAc(SavedAcSnapshot {
                profile: ProfileId::Performance,
                refresh_rate_hz: Some(144),
                keyboard_light_on: true,
            })
        );
    }
}
