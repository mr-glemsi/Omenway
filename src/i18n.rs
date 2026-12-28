#![allow(dead_code)]

use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

pub const SUPPORTED_LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    ("tr", "Türkçe"),
    ("de", "Deutsch"),
    ("fr", "Français"),
    ("es", "Español"),
    ("ru", "Русский"),
    ("zh", "中文"),
    ("pt", "Português"),
];

#[derive(Debug, Clone, Deserialize)]
pub struct Translations {
    pub code: String,
    pub name: String,
    pub nav_overview: String,
    pub nav_fan_power: String,
    pub nav_gpu_display: String,
    pub nav_keyboard: String,
    pub nav_automation: String,
    pub nav_settings: String,
    pub nav_advanced: String,
    pub profile_silent: String,
    pub profile_balanced: String,
    pub profile_performance: String,
    pub profile_custom: String,
    pub max_fan: String,
    pub min_fan: String,
    pub turbo_boost: String,
    pub turbo_off: String,
    pub turbo_efficient: String,
    pub turbo_aggressive: String,
    pub refresh_rate: String,
    pub keyboard_light: String,
    pub apply: String,
    pub reset: String,
    pub dgpu_asleep: String,
    pub dgpu_awake: String,
    pub mux_switch: String,
    pub mux_reboot_note: String,
    pub mux_unsupported: String,
    pub dgpu_wake_apps: String,
    pub dgpu_no_wake_apps: String,
    pub fan_curve_title: String,
    pub fan_curve_hint: String,
    pub fan_curve_enable: String,
    pub battery_health: String,
    pub power_plan: String,
    pub ac_dc_auto: String,
    pub dc_60hz: String,
    pub dc_dim_kbd: String,
    pub game_detect: String,
    pub omen_key: String,
    pub osd_enable: String,
    pub theme_label: String,
    pub theme_system: String,
    pub theme_dark: String,
    pub theme_light: String,
    pub language_label: String,
    pub tray_temp_label: String,
    pub startup_task: String,
    pub admin_notice: String,
    pub hp_services_title: String,
    pub hp_services_stop: String,
    pub hp_services_restore: String,
    pub updates_title: String,
    pub updates_check: String,
    pub updates_banner: String,
    pub diag_title: String,
    pub diag_save: String,
    pub advanced_lock_title: String,
    pub advanced_lock_body: String,
    pub advanced_unlock: String,
    pub disclaimer_footer: String,
}

impl Translations {
    pub fn load(code: &str) -> Self {
        let canonical = match code.trim().to_ascii_lowercase().as_str() {
            "tr" => "tr",
            "de" => "de",
            "fr" => "fr",
            "es" => "es",
            "ru" => "ru",
            "zh" => "zh",
            "pt" => "pt",
            _ => "en",
        };
        static CACHE: OnceLock<Mutex<HashMap<&'static str, Translations>>> = OnceLock::new();
        let map = CACHE.get_or_init(|| Mutex::new(HashMap::with_capacity(8)));
        if let Ok(guard) = map.lock() {
            if let Some(hit) = guard.get(canonical) {
                return hit.clone();
            }
        }
        let json = match canonical {
            "tr" => include_str!("../locales/tr.json"),
            "de" => include_str!("../locales/de.json"),
            "fr" => include_str!("../locales/fr.json"),
            "es" => include_str!("../locales/es.json"),
            "ru" => include_str!("../locales/ru.json"),
            "zh" => include_str!("../locales/zh.json"),
            "pt" => include_str!("../locales/pt.json"),
            _ => include_str!("../locales/en.json"),
        };
        let parsed: Self = serde_json::from_str(json).expect("embedded locale JSON must be valid");
        if let Ok(mut guard) = map.lock() {
            guard.insert(canonical, parsed.clone());
        }
        parsed
    }

    pub fn load_or_detect(configured: Option<&str>) -> Self {
        match configured {
            Some(code) => Self::load(code),
            None => Self::load(detect_windows_language_code()),
        }
    }
}

/// Detects the Windows primary UI language code (falls back to `"en"`).
pub fn detect_windows_language_code() -> &'static str {
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::GetUserDefaultUILanguage;
        let lang_id = unsafe { GetUserDefaultUILanguage() };
        let primary = lang_id & 0x03FF;
        lang_id_to_code(primary)
    }
    #[cfg(not(windows))]
    {
        "en"
    }
}

pub fn lang_id_to_code(primary_lang_id: u16) -> &'static str {
    match primary_lang_id {
        0x1F => "tr", // LANG_TURKISH
        0x07 => "de", // LANG_GERMAN
        0x0C => "fr", // LANG_FRENCH
        0x0A => "es", // LANG_SPANISH
        0x19 => "ru", // LANG_RUSSIAN
        0x04 => "zh", // LANG_CHINESE
        0x16 => "pt", // LANG_PORTUGUESE
        _ => "en",
    }
}

/// Detects whether Windows apps are configured to use Dark Mode (`AppsUseLightTheme == 0`).
pub fn detect_windows_dark_theme() -> bool {
    #[cfg(windows)]
    {
        use windows::core::{HSTRING, PCWSTR};
        use windows::Win32::System::Registry::{
            RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
            REG_DWORD,
        };
        let subkey = HSTRING::from(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
        let value = HSTRING::from("AppsUseLightTheme");
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                0,
                KEY_READ,
                &mut hkey,
            )
            .is_err()
            {
                return true;
            }
            let mut reg_type = REG_DWORD;
            let mut data: u32 = 0;
            let mut size = std::mem::size_of::<u32>() as u32;
            let ok = RegQueryValueExW(
                hkey,
                PCWSTR(value.as_ptr()),
                None,
                Some(&mut reg_type),
                Some(&mut data as *mut u32 as *mut u8),
                Some(&mut size),
            )
            .is_ok();
            let _ = RegCloseKey(hkey);
            if ok {
                data == 0
            } else {
                true
            }
        }
    }
    #[cfg(not(windows))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_8_locales_parse_cleanly() {
        for &(code, _) in SUPPORTED_LANGUAGES {
            let t = Translations::load(code);
            assert_eq!(t.code, code);
            assert!(!t.nav_overview.is_empty());
            assert!(!t.admin_notice.is_empty());
            assert!(!t.disclaimer_footer.is_empty());
        }
    }

    #[test]
    fn windows_lang_id_mapping() {
        assert_eq!(lang_id_to_code(0x1F), "tr");
        assert_eq!(lang_id_to_code(0x07), "de");
        assert_eq!(lang_id_to_code(0x09), "en");
    }
}
