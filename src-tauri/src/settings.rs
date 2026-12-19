use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub auto_memory_boost: bool,
    pub auto_cleanup: bool,
    pub silent_mode: bool,
    pub cleanup_interval_hours: u32,
    pub launch_on_startup: bool,
    pub reduce_animations: bool,
    /// Game Mode preset pill: "balanced" | "performance" | "custom".
    /// Persisted so the UI shows the mode the user actually picked.
    pub game_mode: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            // Background automation is opt-in: a fresh install must not
            // start deleting files or trimming processes on its own.
            auto_memory_boost: false,
            auto_cleanup: false,
            silent_mode: false,
            cleanup_interval_hours: 12,
            launch_on_startup: false,
            reduce_animations: false,
            game_mode: "balanced".to_string(),
        }
    }
}

impl Settings {
    pub fn sanitized(mut self) -> Self {
        self.cleanup_interval_hours = self.cleanup_interval_hours.clamp(1, 168);
        if !matches!(self.game_mode.as_str(), "balanced" | "performance" | "custom") {
            self.game_mode = "balanced".to_string();
        }
        self
    }
}

pub fn settings_path() -> PathBuf {
    let base = dirs::config_dir().unwrap_or_else(|| {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".config")
    });
    base.join("optimakerpro").join("settings.json")
}

/// Write via a temp file + rename so a crash mid-write can never leave a
/// half-written JSON file behind.
pub fn write_atomic(path: &Path, contents: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, contents).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

pub fn load() -> Settings {
    std::fs::read_to_string(settings_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Settings>(&s).ok())
        .unwrap_or_default()
        .sanitized()
}

#[tauri::command]
pub fn load_settings() -> Result<Settings, String> {
    let s = load();
    crate::runtime::apply(&s);
    Ok(s)
}

#[tauri::command]
pub fn save_settings(new_settings: Settings) -> Result<Settings, String> {
    let new_settings = new_settings.sanitized();
    // Apply the startup-registry change first: if Windows refuses it, the
    // settings file stays untouched and the UI can honestly revert the
    // toggle instead of showing a state that was never applied.
    #[cfg(windows)]
    {
        crate::startup::set_launch_on_startup(new_settings.launch_on_startup)?;
    }
    save(&new_settings)?;
    crate::runtime::apply(&new_settings);
    Ok(new_settings)
}

pub fn save(s: &Settings) -> Result<(), String> {
    let json = serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
    write_atomic(&settings_path(), &json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automation_is_opt_in_by_default() {
        let s = Settings::default();
        assert!(!s.auto_cleanup);
        assert!(!s.auto_memory_boost);
        assert!(!s.silent_mode);
        assert!(!s.launch_on_startup);
    }

    #[test]
    fn sanitized_clamps_interval_and_mode() {
        let s = Settings {
            cleanup_interval_hours: 0,
            game_mode: "turbo".to_string(),
            ..Settings::default()
        }
        .sanitized();
        assert_eq!(s.cleanup_interval_hours, 1);
        assert_eq!(s.game_mode, "balanced");

        let s = Settings {
            cleanup_interval_hours: 9999,
            game_mode: "performance".to_string(),
            ..Settings::default()
        }
        .sanitized();
        assert_eq!(s.cleanup_interval_hours, 168);
        assert_eq!(s.game_mode, "performance");
    }

    #[test]
    fn old_settings_file_without_game_mode_still_loads() {
        let json = r#"{"autoMemoryBoost":true,"autoCleanup":true,"silentMode":false,
            "cleanupIntervalHours":6,"launchOnStartup":true,"reduceAnimations":false}"#;
        let s: Settings = serde_json::from_str(json).unwrap();
        assert!(s.auto_cleanup);
        assert_eq!(s.game_mode, "balanced");
    }
}
