use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use thiserror::Error;

pub const APP_NAME: &str = "Omenway";
pub const CONFIG_FILE_NAME: &str = "config.json";
pub const PORTABLE_FLAG_NAME: &str = "portable.flag";

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProfileId {
    Silent,
    #[default]
    Balanced,
    Performance,
    Custom,
}

impl ProfileId {
    pub fn parse_cli(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "silent" | "quiet" | "cool" | "sessiz" => Some(Self::Silent),
            "balanced" | "default" | "dengeli" => Some(Self::Balanced),
            "performance" | "perf" | "performans" => Some(Self::Performance),
            "custom" | "ozel" | "özel" => Some(Self::Custom),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Silent => "silent",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
            Self::Custom => "custom",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TurboBoostMode {
    Disabled,
    #[default]
    Efficient,
    Aggressive,
}

impl TurboBoostMode {
    /// Windows `PERFBOOSTMODE` power setting value index.
    pub fn to_windows_index(self) -> u32 {
        match self {
            Self::Disabled => 0,
            Self::Efficient => 3,  // Efficient Enabled
            Self::Aggressive => 2, // Aggressive
        }
    }

    pub fn from_windows_index(idx: u32) -> Self {
        match idx {
            0 => Self::Disabled,
            3 | 4 | 6 => Self::Efficient,
            _ => Self::Aggressive,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanCurvePoint {
    pub temp_c: u8,
    pub speed_pct: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileConfig {
    pub custom_curve_enabled: bool,
    pub fan_curve: Vec<FanCurvePoint>,
    /// Optional user-chosen CPU Turbo Boost override for this profile.
    /// `None` preserves the existing Windows/system Turbo Boost setting untouched across profile switches.
    #[serde(default)]
    pub turbo_boost: Option<TurboBoostMode>,
    /// Optional Windows power scheme GUID string.
    pub windows_power_plan_guid: Option<String>,
}

impl Default for ProfileConfig {
    fn default() -> Self {
        Self::balanced_default()
    }
}

impl ProfileConfig {
    pub fn silent_default() -> Self {
        Self {
            custom_curve_enabled: false,
            fan_curve: vec![
                FanCurvePoint { temp_c: 45, speed_pct: 22 },
                FanCurvePoint { temp_c: 62, speed_pct: 22 },
                FanCurvePoint { temp_c: 72, speed_pct: 38 },
                FanCurvePoint { temp_c: 82, speed_pct: 65 },
                FanCurvePoint { temp_c: 90, speed_pct: 92 },
            ],
            turbo_boost: None,
            windows_power_plan_guid: None,
        }
    }

    pub fn balanced_default() -> Self {
        Self {
            custom_curve_enabled: false,
            fan_curve: vec![
                FanCurvePoint { temp_c: 45, speed_pct: 30 },
                FanCurvePoint { temp_c: 60, speed_pct: 45 },
                FanCurvePoint { temp_c: 75, speed_pct: 65 },
                FanCurvePoint { temp_c: 85, speed_pct: 85 },
                FanCurvePoint { temp_c: 92, speed_pct: 95 },
            ],
            turbo_boost: None,
            windows_power_plan_guid: None,
        }
    }

    pub fn performance_default() -> Self {
        Self {
            custom_curve_enabled: false,
            fan_curve: vec![
                FanCurvePoint { temp_c: 45, speed_pct: 48 },
                FanCurvePoint { temp_c: 58, speed_pct: 65 },
                FanCurvePoint { temp_c: 70, speed_pct: 82 },
                FanCurvePoint { temp_c: 80, speed_pct: 92 },
                FanCurvePoint { temp_c: 88, speed_pct: 95 },
            ],
            turbo_boost: None,
            windows_power_plan_guid: None,
        }
    }

    pub fn custom_default() -> Self {
        Self {
            custom_curve_enabled: true,
            ..Self::balanced_default()
        }
    }

    /// Ensures points are sorted by temperature and clamped to valid ranges.
    pub fn normalize_curve(&mut self) {
        for p in &mut self.fan_curve {
            p.temp_c = p.temp_c.clamp(25, 100);
            p.speed_pct = p.speed_pct.clamp(0, 100);
        }
        self.fan_curve.sort_by_key(|p| p.temp_c);
        self.fan_curve.dedup_by_key(|p| p.temp_c);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfilesConfig {
    pub silent: ProfileConfig,
    pub balanced: ProfileConfig,
    pub performance: ProfileConfig,
    pub custom: ProfileConfig,
}

impl Default for ProfilesConfig {
    fn default() -> Self {
        Self {
            silent: ProfileConfig::silent_default(),
            balanced: ProfileConfig::balanced_default(),
            performance: ProfileConfig::performance_default(),
            custom: ProfileConfig::custom_default(),
        }
    }
}

impl ProfilesConfig {
    pub fn get(&self, id: ProfileId) -> &ProfileConfig {
        match id {
            ProfileId::Silent => &self.silent,
            ProfileId::Balanced => &self.balanced,
            ProfileId::Performance => &self.performance,
            ProfileId::Custom => &self.custom,
        }
    }

    pub fn get_mut(&mut self, id: ProfileId) -> &mut ProfileConfig {
        match id {
            ProfileId::Silent => &mut self.silent,
            ProfileId::Balanced => &mut self.balanced,
            ProfileId::Performance => &mut self.performance,
            ProfileId::Custom => &mut self.custom,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    System,
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TrayTempSource {
    #[default]
    Off,
    Cpu,
    Gpu,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub theme: ThemeMode,
    /// ISO code (`en`, `tr`, `de`, `fr`, `es`, `ru`, `zh`, `pt`), or `None` for OS auto-detect.
    pub language: Option<String>,
    pub tray_live_temp: TrayTempSource,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            theme: ThemeMode::System,
            language: None,
            tray_live_temp: TrayTempSource::Off,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppProfileRule {
    pub exe_name: String,
    pub profile: ProfileId,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationConfig {
    pub ac_dc_auto_switch: bool,
    pub dc_switch_to_60hz: bool,
    pub dc_dim_keyboard: bool,
    pub auto_game_detect: bool,
    pub app_rules: Vec<AppProfileRule>,
    pub omen_key_enabled: bool,
    pub osd_enabled: bool,
}

impl Default for AutomationConfig {
    fn default() -> Self {
        Self {
            ac_dc_auto_switch: true,
            dc_switch_to_60hz: true,
            dc_dim_keyboard: true,
            auto_game_detect: true,
            app_rules: Vec::new(),
            omen_key_enabled: true,
            osd_enabled: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdvancedConfig {
    /// User must explicitly acknowledge hardware-level risk before unlocking Advanced Settings.
    pub disclaimer_accepted: bool,
    /// Emergency thermal failsafe threshold (°C) that forces Max Fan.
    pub failsafe_temp_c: u8,
    /// Temperature rise hysteresis (°C) before ramping fans up.
    pub hysteresis_up_c: u8,
    /// Temperature drop hysteresis (°C) before ramping fans down.
    pub hysteresis_down_c: u8,
    /// Delay (seconds) temperature must stay past hysteresis band before changing fan speed.
    pub response_delay_secs: u8,
    /// Watchdog refresh interval (seconds) for manual fan levels (HP BIOS resets ~120s).
    pub watchdog_interval_secs: u16,
    /// Optional raw BIOS max fan level override (None = auto-detect, e.g. 55 on V1, 100 on V2).
    pub max_fan_level_override: Option<u8>,
    /// Override for V1 `SetFanLevel(0,0)` auto floor clear (`None` = use board safety profile).
    pub allow_v1_floor_clear: Option<bool>,
}

impl Default for AdvancedConfig {
    fn default() -> Self {
        Self {
            disclaimer_accepted: false,
            failsafe_temp_c: 95,
            hysteresis_up_c: 5,
            hysteresis_down_c: 7,
            response_delay_secs: 3,
            watchdog_interval_secs: 45,
            max_fan_level_override: None,
            allow_v1_floor_clear: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyboardConfig {
    pub enabled: bool,
    pub brightness_pct: u8,
    /// 0 = Static, 1 = Breathing, 2 = ColorCycle, 3 = Off
    pub effect: i32,
    pub zone_colors: [[u8; 3]; 4],
}

impl Default for KeyboardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            brightness_pct: 100,
            effect: 0,
            zone_colors: [[16, 185, 129]; 4],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub schema_version: u32,
    pub active_profile: ProfileId,
    pub profiles: ProfilesConfig,
    pub ui: UiConfig,
    pub keyboard: KeyboardConfig,
    /// Persisted MUX preference (0 = Hybrid, 1 = Discrete) used as UI fallback when BIOS doesn't report live state.
    pub last_mux_mode: Option<u8>,
    pub automation: AutomationConfig,
    pub advanced: AdvancedConfig,
    pub start_with_windows: bool,
    pub check_updates_on_startup: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: 6,
            active_profile: ProfileId::Balanced,
            profiles: ProfilesConfig::default(),
            ui: UiConfig::default(),
            keyboard: KeyboardConfig::default(),
            last_mux_mode: None,
            automation: AutomationConfig::default(),
            advanced: AdvancedConfig::default(),
            start_with_windows: false,
            check_updates_on_startup: true,
        }
    }
}

impl AppConfig {
    /// One-time config migrations:
    /// - v4: Silent, Balanced, and Performance use `AUTO` (custom_curve_enabled = false).
    /// - v5: Clear automatic Turbo Boost overrides across all profiles so Windows's current
    ///   Turbo Boost setting is preserved untouched until the user explicitly changes it in-app.
    /// - v6: Refresh default AUTO curves to prevent 8BD4 EC thermal-latch spikes at 70°C and
    ///   HasMaxFanFreeze ceilings (never touches user Turbo Boost or Custom curve).
    pub fn migrate_if_needed(&mut self) -> bool {
        let mut changed = false;
        if self.schema_version < 4 {
            let silent_def = ProfileConfig::silent_default();
            self.profiles.silent.custom_curve_enabled = false;
            self.profiles.silent.fan_curve = silent_def.fan_curve;

            let bal_def = ProfileConfig::balanced_default();
            self.profiles.balanced.custom_curve_enabled = false;
            self.profiles.balanced.fan_curve = bal_def.fan_curve;

            let perf_def = ProfileConfig::performance_default();
            self.profiles.performance.custom_curve_enabled = false;
            self.profiles.performance.fan_curve = perf_def.fan_curve;

            self.schema_version = 4;
            changed = true;
        }
        if self.schema_version < 5 {
            self.profiles.silent.turbo_boost = None;
            self.profiles.balanced.turbo_boost = None;
            self.profiles.performance.turbo_boost = None;
            self.profiles.custom.turbo_boost = None;
            self.schema_version = 5;
            changed = true;
        }
        if self.schema_version < 6 {
            if !self.profiles.silent.custom_curve_enabled {
                self.profiles.silent.fan_curve = ProfileConfig::silent_default().fan_curve;
            }
            if !self.profiles.balanced.custom_curve_enabled {
                self.profiles.balanced.fan_curve = ProfileConfig::balanced_default().fan_curve;
            }
            if !self.profiles.performance.custom_curve_enabled {
                self.profiles.performance.fan_curve = ProfileConfig::performance_default().fan_curve;
            }
            self.schema_version = 6;
            changed = true;
        }
        changed
    }

    pub fn sanitize(&mut self) {
        self.profiles.silent.normalize_curve();
        self.profiles.balanced.normalize_curve();
        self.profiles.performance.normalize_curve();
        self.profiles.custom.normalize_curve();
        self.keyboard.brightness_pct = self.keyboard.brightness_pct.min(100);
        self.keyboard.effect = self.keyboard.effect.clamp(0, 3);
        if let Some(ref mut m) = self.last_mux_mode {
            *m = (*m).min(1);
        }
        self.advanced.failsafe_temp_c = self.advanced.failsafe_temp_c.clamp(80, 105);
        self.advanced.hysteresis_up_c = self.advanced.hysteresis_up_c.clamp(1, 15);
        self.advanced.hysteresis_down_c = self.advanced.hysteresis_down_c.clamp(1, 20);
        self.advanced.response_delay_secs = self.advanced.response_delay_secs.clamp(0, 30);
        self.advanced.watchdog_interval_secs = self.advanced.watchdog_interval_secs.clamp(15, 90);
        if let Some(ref mut lvl) = self.advanced.max_fan_level_override {
            *lvl = (*lvl).clamp(30, 100);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageMode {
    Portable,
    AppData,
}

#[derive(Debug, Clone)]
pub struct ConfigStore {
    pub mode: StorageMode,
    pub data_dir: PathBuf,
    pub config_path: PathBuf,
}

impl ConfigStore {
    /// Detects Portable vs Installed (`%APPDATA%\Omenway`) mode.
    /// Portable mode activates if `portable.flag` or `config.json` exists next to the executable.
    pub fn detect() -> Self {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let appdata_dir = std::env::var_os("APPDATA").map(PathBuf::from);
        Self::detect_from(exe_dir.as_deref(), appdata_dir.as_deref())
    }

    pub fn detect_from(exe_dir: Option<&Path>, appdata_dir: Option<&Path>) -> Self {
        if let Some(dir) = exe_dir {
            if dir.join(PORTABLE_FLAG_NAME).exists() || dir.join(CONFIG_FILE_NAME).exists() {
                return Self {
                    mode: StorageMode::Portable,
                    data_dir: dir.to_path_buf(),
                    config_path: dir.join(CONFIG_FILE_NAME),
                };
            }
        }

        let base = appdata_dir
            .map(|p| p.join(APP_NAME))
            .or_else(|| exe_dir.map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));

        Self {
            mode: StorageMode::AppData,
            config_path: base.join(CONFIG_FILE_NAME),
            data_dir: base,
        }
    }

    #[allow(dead_code)]
    pub fn from_dir(dir: PathBuf, mode: StorageMode) -> Self {
        Self {
            config_path: dir.join(CONFIG_FILE_NAME),
            data_dir: dir,
            mode,
        }
    }

    /// Loads config from disk; returns defaults if missing.
    /// If the config file is corrupted, backs it up as `config.json.corrupt` and falls back to defaults.
    pub fn load(&self) -> AppConfig {
        if !self.config_path.exists() {
            return AppConfig::default();
        }
        match fs::read_to_string(&self.config_path) {
            Ok(raw) => match serde_json::from_str::<AppConfig>(&raw) {
                Ok(mut cfg) => {
                    let migrated = cfg.migrate_if_needed();
                    cfg.sanitize();
                    if migrated {
                        let _ = self.save(&cfg);
                    }
                    cfg
                }
                Err(_) => {
                    let backup = self.config_path.with_extension("json.corrupt");
                    let _ = fs::rename(&self.config_path, backup);
                    AppConfig::default()
                }
            },
            Err(_) => AppConfig::default(),
        }
    }

    /// Atomically writes config via `.tmp` + `sync_all` + atomic replace.
    /// Skips disk I/O completely when serialized JSON matches the last written snapshot.
    pub fn save(&self, config: &AppConfig) -> Result<(), ConfigError> {
        let mut normalized = config.clone();
        normalized.sanitize();
        let json = serde_json::to_string_pretty(&normalized)?;

        static LAST_SAVED: Mutex<Option<(PathBuf, String)>> = Mutex::new(None);
        if let Ok(guard) = LAST_SAVED.lock() {
            if let Some((ref p, ref prev)) = *guard {
                if p == &self.config_path && prev == &json && self.config_path.exists() {
                    return Ok(());
                }
            }
        }

        fs::create_dir_all(&self.data_dir)?;

        let tmp_path = self.config_path.with_extension("json.tmp");
        {
            let mut file = File::create(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
        }

        atomic_replace(&tmp_path, &self.config_path)?;
        if let Ok(mut guard) = LAST_SAVED.lock() {
            *guard = Some((self.config_path.clone(), json));
        }
        Ok(())
    }
}

fn atomic_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };

        let src: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
        let dst: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: `src` and `dst` are valid NUL-terminated UTF-16 buffers alive for this call.
        unsafe {
            MoveFileExW(
                PCWSTR(src.as_ptr()),
                PCWSTR(dst.as_ptr()),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
            .map_err(|e| std::io::Error::from_raw_os_error(e.code().0))?;
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        fs::rename(from, to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("omenway_test_{label}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn portable_mode_detected_via_flag() {
        let exe_dir = unique_temp_dir("portable_flag");
        let appdata = unique_temp_dir("appdata_unused");
        File::create(exe_dir.join(PORTABLE_FLAG_NAME)).unwrap();

        let store = ConfigStore::detect_from(Some(&exe_dir), Some(&appdata));
        assert_eq!(store.mode, StorageMode::Portable);
        assert_eq!(store.data_dir, exe_dir);

        let _ = fs::remove_dir_all(&exe_dir);
        let _ = fs::remove_dir_all(&appdata);
    }

    #[test]
    fn appdata_mode_when_no_local_markers() {
        let exe_dir = unique_temp_dir("installed_exe");
        let appdata = unique_temp_dir("installed_appdata");

        let store = ConfigStore::detect_from(Some(&exe_dir), Some(&appdata));
        assert_eq!(store.mode, StorageMode::AppData);
        assert_eq!(store.data_dir, appdata.join(APP_NAME));

        let _ = fs::remove_dir_all(&exe_dir);
        let _ = fs::remove_dir_all(&appdata);
    }

    #[test]
    fn atomic_save_and_load_roundtrip() {
        let dir = unique_temp_dir("roundtrip");
        let store = ConfigStore::from_dir(dir.clone(), StorageMode::Portable);

        let mut cfg = AppConfig::default();
        cfg.active_profile = ProfileId::Performance;
        cfg.advanced.failsafe_temp_c = 93;
        cfg.profiles.custom.fan_curve = vec![
            FanCurvePoint { temp_c: 80, speed_pct: 90 },
            FanCurvePoint { temp_c: 50, speed_pct: 30 },
        ];

        store.save(&cfg).unwrap();
        assert!(!store.config_path.with_extension("json.tmp").exists());

        let loaded = store.load();
        assert_eq!(loaded.active_profile, ProfileId::Performance);
        assert_eq!(loaded.advanced.failsafe_temp_c, 93);
        assert_eq!(loaded.profiles.custom.fan_curve[0].temp_c, 50);
        assert_eq!(loaded.profiles.custom.fan_curve[1].temp_c, 80);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_config_recovers_to_default() {
        let dir = unique_temp_dir("corrupt");
        let store = ConfigStore::from_dir(dir.clone(), StorageMode::Portable);
        fs::write(&store.config_path, "{ broken json").unwrap();

        let loaded = store.load();
        assert_eq!(loaded.active_profile, ProfileId::Balanced);
        assert!(store.config_path.with_extension("json.corrupt").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
