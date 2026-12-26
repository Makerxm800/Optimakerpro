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
    /// Appearance: "light" | "dark" | "device" (device follows the OS).
    pub theme: String,
    /// UI text size: "small" | "normal" | "large".
    pub text_size: String,
    /// Optimizations list view: "recommended" | "all".
    pub tweak_view: String,
    /// Optimizations sort: "recommended" | "newest" | "name" | "impact".
    pub tweak_sort: String,
    /// Optimizations category filter last picked.
    pub tweak_category: String,
    /// Optimization ids the user ticked for the Optimize button.
    /// Fresh install: empty — every toggle starts OFF, nothing is
    /// pre-selected or applied until the user chooses it.
    pub selected_tweaks: Vec<String>,
    /// "Create a restore point first" tick, remembered.
    pub restore_point_first: bool,
    /// Ask before permanently deleting junk. Off by default like
    /// every other toggle; the Recycle Bin always asks regardless.
    pub confirm_before_clean: bool,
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
            theme: "device".to_string(),
            text_size: "normal".to_string(),
            tweak_view: "recommended".to_string(),
            tweak_sort: "recommended".to_string(),
            tweak_category: "all".to_string(),
            selected_tweaks: Vec::new(),
            restore_point_first: false,
            confirm_before_clean: false,
        }
    }
}

impl Settings {
    pub fn sanitized(mut self) -> Self {
        self.cleanup_interval_hours = self.cleanup_interval_hours.clamp(1, 168);
        if !matches!(self.game_mode.as_str(), "balanced" | "performance" | "custom") {
            self.game_mode = "balanced".to_string();
        }
        if !matches!(self.theme.as_str(), "light" | "dark" | "device") {
            self.theme = "device".to_string();
        }
        if !matches!(self.text_size.as_str(), "small" | "normal" | "large") {
            self.text_size = "normal".to_string();
        }
        if !matches!(self.tweak_view.as_str(), "recommended" | "all") {
            self.tweak_view = "recommended".to_string();
        }
        if !matches!(
            self.tweak_sort.as_str(),
            "recommended" | "newest" | "name" | "impact"
        ) {
            self.tweak_sort = "recommended".to_string();
        }
        if !matches!(
            self.tweak_category.as_str(),
            "all" | "fps" | "network" | "qol" | "privacy"
        ) {
            self.tweak_category = "all".to_string();
        }
        // Keep only plausible ids, de-duplicated, bounded.
        let mut seen = std::collections::HashSet::new();
        self.selected_tweaks.retain(|id| {
            id.len() <= 64
                && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && seen.insert(id.clone())
        });
        self.selected_tweaks.truncate(64);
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
pub async fn load_settings() -> Result<Settings, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let s = load();
        crate::runtime::apply(&s);
        s
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn save_settings(new_settings: Settings) -> Result<Settings, String> {
    tauri::async_runtime::spawn_blocking(move || save_settings_impl(new_settings))
        .await
        .map_err(|e| e.to_string())?
}

fn save_settings_impl(new_settings: Settings) -> Result<Settings, String> {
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
    fn fresh_install_every_toggle_off_nothing_preselected() {
        let s = Settings::default();
        assert!(!s.auto_memory_boost && !s.auto_cleanup && !s.silent_mode);
        assert!(!s.launch_on_startup && !s.reduce_animations);
        assert!(!s.restore_point_first && !s.confirm_before_clean);
        assert!(s.selected_tweaks.is_empty(), "no optimization pre-ticked");
        assert_eq!(s.theme, "device");
    }

    #[test]
    fn saved_choices_round_trip_and_survive_upgrade() {
        // A v1.2.2 settings file (no new fields) loads with defaults for
        // the new fields and the user's old choices intact.
        let old = r#"{"autoMemoryBoost":true,"silentMode":true,"gameMode":"performance"}"#;
        let s: Settings = serde_json::from_str(old).unwrap();
        let s = s.sanitized();
        assert!(s.auto_memory_boost && s.silent_mode);
        assert_eq!(s.game_mode, "performance");
        assert_eq!(s.theme, "device");
        assert!(s.selected_tweaks.is_empty());
        // New choices save -> reload identical.
        let mut s = s;
        s.theme = "light".to_string();
        s.tweak_view = "all".to_string();
        s.tweak_sort = "newest".to_string();
        s.selected_tweaks = vec!["game_dvr_off".to_string(), "ultimate_performance".to_string()];
        let json = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.theme, "light");
        assert_eq!(back.tweak_view, "all");
        assert_eq!(back.tweak_sort, "newest");
        assert_eq!(back.selected_tweaks, s.selected_tweaks);
        assert!(back.auto_memory_boost, "existing choices preserved");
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
